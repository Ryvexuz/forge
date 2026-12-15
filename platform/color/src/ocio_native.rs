//! Dynamic C-ABI wrapper for OpenColorIO 2.6.0 (`shared/native/opencolorio-2.6.0`).
//!
//! Uses Foundation's native locator. Linux also accepts an absolute SDK prefix in
//! `FORGE_OCIO_DIR` (or `BROADSWORD_OCIO_DIR`).
//! Put `libocio_c_bridge.so` in the SDK's `lib/` or set `FORGE_OCIO_BRIDGE_DIR` to the
//! absolute directory containing the separately built bridge. The SDK tools live in `bin/`.
//! With both `FORGE_OCIO_DIR` and `FORGE_OCIO_BRIDGE_DIR` set, build from the workspace root.
//! ```sh
//! c++ -std=c++17 -O2 -shared -fPIC -Wall -Wextra -Werror -fvisibility=hidden \
//!   -I"$FORGE_OCIO_DIR/include" platform/color/native/ocio_c_bridge.cpp \
//!   "$FORGE_OCIO_DIR/lib/libOpenColorIO.so.2.6" -Wl,-z,defs -Wl,-rpath,'$ORIGIN' \
//!   -o "$FORGE_OCIO_BRIDGE_DIR/libocio_c_bridge.so"
//! ```
//!
//! Preloads the runtime and `ocio_c_bridge` via `foundation::dynlib::DynLib::open_in_dir`
//! and enforces OCIO's thread-safety contract in the Rust type system:
//! - [`OcioConfig`], [`OcioProcessor`], and [`OcioCpuProcessor`] are `!Send + !Sync`.
//! - [`OcioStaticCpuProcessor`] verifies `!is_dynamic()` at construction and is `Send + Sync`
//!   for lock-free parallel pixel processing across worker threads.

use core::ffi::{CStr, c_char};
use core::fmt;
use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::ptr::null_mut;
use std::ffi::CString;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use foundation::dynlib::{DynLib, DynLibError};
use foundation::native::{NativeError, NativeLib};

use crate::boundary::{
    BoundaryError, MAX_BUFFER_PIXELS, MAX_IMAGE_HEIGHT, MAX_IMAGE_WIDTH, check_no_links,
    validate_safe_rel_path,
};
use crate::ocio::WorkingSpace;

pub const BUILTIN_STUDIO_CONFIG_V5: &str = "ocio://studio-config-v5.0.0_aces-v2.1_ocio-v2.6";
pub const BUILTIN_CG_CONFIG_V5: &str = "ocio://cg-config-v5.0.0_aces-v2.1_ocio-v2.6";
pub const EXPECTED_OCIO_MAJOR: u32 = 2;
pub use crate::ocio_lut::{
    BakedLut3D, DEFAULT_ACES_DISPLAY, DEFAULT_ACES_VIEW_P3_D65, DEFAULT_ACES_VIEW_SDR_REC709,
    LutDomain, SharedAcesDisplayContext, bake_aces_srgb_lut3d, bake_lut3d,
    create_aces_srgb_display_processor, create_colorspace_processor, create_display_view_processor,
    rgba32f_to_rgba8_bytes, rgba32f_to_rgba8_clamped, srgb_rgba8_to_linear_rgba32f,
};
pub const EXPECTED_OCIO_MINOR: u32 = 6;

const BSW_OCIO_OK: i32 = 0;
const BSW_OCIO_ERR_INVALID_ARG: i32 = 1;
const BSW_OCIO_ERR_MISSING_FILE: i32 = 2;
const BSW_OCIO_ERR_OCIO: i32 = 3;

#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransformDirection {
    Forward = 0,
    Inverse = 1,
}

#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LutInterpolation {
    Default = 0,
    Nearest = 1,
    Linear = 2,
    Tetrahedral = 3,
    Best = 4,
}

#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExposureContrastStyle {
    Linear = 0,
    Video = 1,
    Logarithmic = 2,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExposureContrastParams {
    pub style: ExposureContrastStyle,
    pub exposure: f64,
    pub contrast: f64,
    pub gamma: f64,
    pub pivot: f64,
    pub exposure_dynamic: bool,
    pub contrast_dynamic: bool,
    pub gamma_dynamic: bool,
    pub direction: TransformDirection,
}

impl Default for ExposureContrastParams {
    fn default() -> Self {
        Self {
            style: ExposureContrastStyle::Linear,
            exposure: 0.0,
            contrast: 1.0,
            gamma: 1.0,
            pivot: 0.18,
            exposure_dynamic: false,
            contrast_dynamic: false,
            gamma_dynamic: false,
            direction: TransformDirection::Forward,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcioNativeError {
    Locator(String),
    DynLib(DynLibError),
    MissingDirectory { path: PathBuf, reason: String },
    Boundary(BoundaryError),
    InvalidArgument(String),
    MissingFile(String),
    Ocio(String),
    Internal(String),
    DynamicProcessorNotThreadSafe,
    UnsupportedVersion { actual: String },
}

impl fmt::Display for OcioNativeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locator(msg) => write!(f, "OCIO native locator error: {msg}"),
            Self::DynLib(err) => write!(f, "OCIO dynamic library error: {err}"),
            Self::MissingDirectory { path, reason } => {
                write!(f, "OCIO native directory invalid at {}: {reason}", path.display())
            }
            Self::Boundary(err) => write!(f, "{err}"),
            Self::InvalidArgument(msg) => write!(f, "OCIO invalid argument: {msg}"),
            Self::MissingFile(msg) => write!(f, "OCIO missing file: {msg}"),
            Self::Ocio(msg) => write!(f, "OpenColorIO error: {msg}"),
            Self::Internal(msg) => write!(f, "OCIO bridge internal error: {msg}"),
            Self::DynamicProcessorNotThreadSafe => write!(
                f,
                "cannot promote dynamic CPUProcessor (`isDynamic() == true`) to Send + Sync OcioStaticCpuProcessor"
            ),
            Self::UnsupportedVersion { actual } => {
                write!(f, "unsupported OpenColorIO version `{actual}` (expected {EXPECTED_OCIO_MAJOR}.{EXPECTED_OCIO_MINOR}.x)")
            }
        }
    }
}

impl std::error::Error for OcioNativeError {}

impl From<NativeError> for OcioNativeError {
    fn from(err: NativeError) -> Self {
        Self::Locator(err.to_string())
    }
}

impl From<DynLibError> for OcioNativeError {
    fn from(err: DynLibError) -> Self {
        Self::DynLib(err)
    }
}

impl From<BoundaryError> for OcioNativeError {
    fn from(err: BoundaryError) -> Self {
        Self::Boundary(err)
    }
}

/// Maps `color::ocio::WorkingSpace` to the canonical ACES 2.1 / OCIO 2.6 config color space name.
#[must_use]
pub const fn ocio_colorspace_name(ws: WorkingSpace) -> &'static str {
    match ws {
        WorkingSpace::LinearSrgb => "Linear Rec.709 (sRGB)",
        WorkingSpace::AcesCg => "ACEScg",
    }
}

#[repr(C)]
struct BswOcioConfig {
    _private: [u8; 0],
}

#[repr(C)]
struct BswOcioProcessor {
    _private: [u8; 0],
}

#[repr(C)]
struct BswOcioCpuProcessor {
    _private: [u8; 0],
}

type FnLastError = unsafe extern "C" fn() -> *const c_char;
type FnVersion = unsafe extern "C" fn() -> *const c_char;
type FnVersionHex = unsafe extern "C" fn() -> i32;
type FnConfigCreateRaw = unsafe extern "C" fn(*mut *mut BswOcioConfig) -> i32;
type FnConfigFromBuiltin = unsafe extern "C" fn(*const c_char, *mut *mut BswOcioConfig) -> i32;
type FnConfigFromFile = unsafe extern "C" fn(*const c_char, *mut *mut BswOcioConfig) -> i32;
type FnConfigDestroy = unsafe extern "C" fn(*mut BswOcioConfig);
type FnConfigValidate = unsafe extern "C" fn(*const BswOcioConfig) -> i32;
type FnConfigGetCacheId = unsafe extern "C" fn(*const BswOcioConfig, *mut *const c_char) -> i32;
type FnConfigGetNumColorSpaces = unsafe extern "C" fn(*const BswOcioConfig, *mut i32) -> i32;
type FnConfigGetColorSpaceName =
    unsafe extern "C" fn(*const BswOcioConfig, i32, *mut *const c_char) -> i32;
type FnConfigGetNumDisplays = unsafe extern "C" fn(*const BswOcioConfig, *mut i32) -> i32;
type FnConfigGetDisplayName =
    unsafe extern "C" fn(*const BswOcioConfig, i32, *mut *const c_char) -> i32;
type FnConfigGetDefaultDisplay = unsafe extern "C" fn(*const BswOcioConfig, *mut *const c_char) -> i32;
type FnConfigGetNumViews =
    unsafe extern "C" fn(*const BswOcioConfig, *const c_char, *mut i32) -> i32;
type FnConfigGetViewName =
    unsafe extern "C" fn(*const BswOcioConfig, *const c_char, i32, *mut *const c_char) -> i32;
type FnConfigGetDefaultView =
    unsafe extern "C" fn(*const BswOcioConfig, *const c_char, *mut *const c_char) -> i32;
type FnGetProcessorColorSpace = unsafe extern "C" fn(
    *const BswOcioConfig,
    *const c_char,
    *const c_char,
    *mut *mut BswOcioProcessor,
) -> i32;
type FnGetProcessorDisplayView = unsafe extern "C" fn(
    *const BswOcioConfig,
    *const c_char,
    *const c_char,
    *const c_char,
    i32,
    *mut *mut BswOcioProcessor,
) -> i32;
type FnGetProcessorFileTransform = unsafe extern "C" fn(
    *const BswOcioConfig,
    *const c_char,
    *const c_char,
    i32,
    i32,
    *mut *mut BswOcioProcessor,
) -> i32;
type FnGetProcessorExposureContrast = unsafe extern "C" fn(
    *const BswOcioConfig,
    i32,
    f64,
    f64,
    f64,
    f64,
    i32,
    i32,
    i32,
    i32,
    *mut *mut BswOcioProcessor,
) -> i32;
type FnProcessorDestroy = unsafe extern "C" fn(*mut BswOcioProcessor);
type FnProcessorGetDefaultCpu =
    unsafe extern "C" fn(*const BswOcioProcessor, *mut *mut BswOcioCpuProcessor) -> i32;
type FnCpuDestroy = unsafe extern "C" fn(*mut BswOcioCpuProcessor);
type FnCpuBoolQuery = unsafe extern "C" fn(*const BswOcioCpuProcessor, *mut i32) -> i32;
type FnCpuSetDynamicExposure = unsafe extern "C" fn(*mut BswOcioCpuProcessor, f64) -> i32;
type FnCpuApplyPackedF32 =
    unsafe extern "C" fn(*const BswOcioCpuProcessor, *mut f32, i64, i64, i32) -> i32;

struct OcioApi {
    last_error: FnLastError,
    version: FnVersion,
    version_hex: FnVersionHex,
    config_create_raw: FnConfigCreateRaw,
    config_from_builtin: FnConfigFromBuiltin,
    config_from_file: FnConfigFromFile,
    config_destroy: FnConfigDestroy,
    config_validate: FnConfigValidate,
    config_get_cache_id: FnConfigGetCacheId,
    config_get_num_color_spaces: FnConfigGetNumColorSpaces,
    config_get_color_space_name: FnConfigGetColorSpaceName,
    config_get_num_displays: FnConfigGetNumDisplays,
    config_get_display_name: FnConfigGetDisplayName,
    config_get_default_display: FnConfigGetDefaultDisplay,
    config_get_num_views: FnConfigGetNumViews,
    config_get_view_name: FnConfigGetViewName,
    config_get_default_view: FnConfigGetDefaultView,
    get_processor_colorspace: FnGetProcessorColorSpace,
    get_processor_display_view: FnGetProcessorDisplayView,
    get_processor_file_transform: FnGetProcessorFileTransform,
    get_processor_exposure_contrast: FnGetProcessorExposureContrast,
    processor_destroy: FnProcessorDestroy,
    processor_get_default_cpu: FnProcessorGetDefaultCpu,
    cpu_destroy: FnCpuDestroy,
    cpu_is_dynamic: FnCpuBoolQuery,
    cpu_is_noop: FnCpuBoolQuery,
    cpu_has_channel_crosstalk: FnCpuBoolQuery,
    cpu_set_dynamic_exposure: FnCpuSetDynamicExposure,
    cpu_apply_packed_f32: FnCpuApplyPackedF32,
}

struct OcioBridge {
    bin_dir: PathBuf,
    _libs: Vec<DynLib>,
    api: OcioApi,
}

// SAFETY: `OcioBridge` holds `DynLib` handles (which are `Send + Sync`) and immutable function
// pointers loaded from `ocio_c_bridge`. Actual per-object thread safety is enforced by
// `!Send + !Sync` on `OcioConfig`/`OcioProcessor`/`OcioCpuProcessor` and `!is_dynamic()` on
// `OcioStaticCpuProcessor`.
unsafe impl Send for OcioBridge {}
// SAFETY: `OcioBridge` holds `DynLib` handles and immutable C-ABI function pointers only.
unsafe impl Sync for OcioBridge {}

static OCIO_BRIDGE: OnceLock<Result<OcioBridge, OcioNativeError>> = OnceLock::new();

#[cfg(windows)]
const WINDOWS_PRELOAD_DLLS: &[&str] = &[
    "libunwind.dll",
    "libc++.dll",
    "libz-1.dll",
    "libbz2-1.dll",
    "liblzma-5.dll",
    "libzstd.dll",
    "libcrypto-4-x64.dll",
    "libssl-4-x64.dll",
    "libminizip-ng-1.dll",
    "libexpat-1.dll",
    "libImath-3_2.dll",
    "libyaml-cpp.dll",
    "libOpenColorIO_2_6.dll",
];

fn locate_ocio_root() -> Result<PathBuf, OcioNativeError> {
    // Foundation confines relative overrides and config entries to the Forge root.
    // A Linux SDK can also be installed outside the checkout. Only an explicit
    // per-library environment override may select such a prefix.
    #[cfg(target_os = "linux")]
    for name in [NativeLib::Ocio.env_var(), NativeLib::Ocio.compat_env_var()] {
        if let Ok(value) = std::env::var(name)
            && !value.is_empty()
        {
            if value.starts_with('/') {
                let root = Path::new(&value);
                if value.starts_with("//") || root.components().any(|c| c == Component::ParentDir) {
                    return Err(OcioNativeError::Locator(format!(
                        "invalid absolute SDK path in {name}: {value}"
                    )));
                }
                return Ok(root.to_owned());
            }
            break;
        }
    }
    Ok(foundation::native::resolve_from_manifest_or_cwd(
        NativeLib::Ocio,
        option_env!("CARGO_MANIFEST_DIR"),
    )?)
}

/// Resolves the runtime library directory (`clang64/bin` on Windows, `lib` on Linux).
pub fn resolve_ocio_bin_dir() -> Result<PathBuf, OcioNativeError> {
    let root = locate_ocio_root()?;
    #[cfg(windows)]
    let bin_dir = {
        let clang64_bin = root.join("clang64").join("bin");
        if clang64_bin.is_dir() {
            clang64_bin
        } else {
            root.join("bin")
        }
    };
    #[cfg(not(windows))]
    let bin_dir = {
        let lib_dir = root.join("lib");
        if lib_dir.is_dir() {
            lib_dir
        } else {
            root.join("bin")
        }
    };
    if !bin_dir.is_dir() {
        return Err(OcioNativeError::MissingDirectory {
            path: bin_dir,
            reason: "OpenColorIO binary directory does not exist".to_string(),
        });
    }
    Ok(bin_dir)
}

fn load_bridge() -> Result<OcioBridge, OcioNativeError> {
    let bin_dir = resolve_ocio_bin_dir()?;
    let mut libs = Vec::new();

    #[cfg(windows)]
    {
        for dll in WINDOWS_PRELOAD_DLLS {
            libs.push(DynLib::open_in_dir(&bin_dir, dll)?);
        }
        let bridge_lib = DynLib::open_in_dir(&bin_dir, "ocio_c_bridge.dll")?;
        libs.push(bridge_lib);
    }

    #[cfg(target_os = "linux")]
    {
        // Prefer the bridge's DT_NEEDED name, even without a development symlink.
        // Older bundles ship just libOpenColorIO.so. Never retry a failed load
        // with a different library or search the system library path.
        let soname = "libOpenColorIO.so.2.6";
        let missing = bin_dir
            .join(soname)
            .symlink_metadata()
            .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound);
        let runtime = if missing && bin_dir.join("libOpenColorIO.so").is_file() {
            "libOpenColorIO.so"
        } else {
            soname
        };
        libs.push(DynLib::open_in_dir(&bin_dir, runtime)?);
        let bridge_dir = std::env::var_os("FORGE_OCIO_BRIDGE_DIR").map(PathBuf::from);
        libs.push(DynLib::open_in_dir(
            bridge_dir.as_deref().unwrap_or(&bin_dir),
            "libocio_c_bridge.so",
        )?);
    }

    #[cfg(target_os = "macos")]
    {
        libs.push(DynLib::open_in_dir(&bin_dir, "libOpenColorIO.dylib")?);
        libs.push(DynLib::open_in_dir(&bin_dir, "libocio_c_bridge.dylib")?);
    }

    let bridge = libs
        .last()
        .ok_or_else(|| OcioNativeError::Internal("bridge library not loaded".to_string()))?;

    // SAFETY: Each symbol name and function-pointer type matches the `extern "C"` exports in
    // `platform/color/native/ocio_c_bridge.cpp`.
    let api = unsafe {
        OcioApi {
            last_error: bridge.symbol_str("bsw_ocio_last_error")?,
            version: bridge.symbol_str("bsw_ocio_version")?,
            version_hex: bridge.symbol_str("bsw_ocio_version_hex")?,
            config_create_raw: bridge.symbol_str("bsw_ocio_config_create_raw")?,
            config_from_builtin: bridge.symbol_str("bsw_ocio_config_from_builtin")?,
            config_from_file: bridge.symbol_str("bsw_ocio_config_from_file")?,
            config_destroy: bridge.symbol_str("bsw_ocio_config_destroy")?,
            config_validate: bridge.symbol_str("bsw_ocio_config_validate")?,
            config_get_cache_id: bridge.symbol_str("bsw_ocio_config_get_cache_id")?,
            config_get_num_color_spaces: bridge.symbol_str("bsw_ocio_config_get_num_color_spaces")?,
            config_get_color_space_name: bridge.symbol_str("bsw_ocio_config_get_color_space_name")?,
            config_get_num_displays: bridge.symbol_str("bsw_ocio_config_get_num_displays")?,
            config_get_display_name: bridge.symbol_str("bsw_ocio_config_get_display_name")?,
            config_get_default_display: bridge.symbol_str("bsw_ocio_config_get_default_display")?,
            config_get_num_views: bridge.symbol_str("bsw_ocio_config_get_num_views")?,
            config_get_view_name: bridge.symbol_str("bsw_ocio_config_get_view_name")?,
            config_get_default_view: bridge.symbol_str("bsw_ocio_config_get_default_view")?,
            get_processor_colorspace: bridge.symbol_str("bsw_ocio_config_get_processor_colorspace")?,
            get_processor_display_view: bridge
                .symbol_str("bsw_ocio_config_get_processor_display_view")?,
            get_processor_file_transform: bridge
                .symbol_str("bsw_ocio_config_get_processor_file_transform")?,
            get_processor_exposure_contrast: bridge
                .symbol_str("bsw_ocio_config_get_processor_exposure_contrast")?,
            processor_destroy: bridge.symbol_str("bsw_ocio_processor_destroy")?,
            processor_get_default_cpu: bridge.symbol_str("bsw_ocio_processor_get_default_cpu")?,
            cpu_destroy: bridge.symbol_str("bsw_ocio_cpu_processor_destroy")?,
            cpu_is_dynamic: bridge.symbol_str("bsw_ocio_cpu_is_dynamic")?,
            cpu_is_noop: bridge.symbol_str("bsw_ocio_cpu_is_noop")?,
            cpu_has_channel_crosstalk: bridge.symbol_str("bsw_ocio_cpu_has_channel_crosstalk")?,
            cpu_set_dynamic_exposure: bridge.symbol_str("bsw_ocio_cpu_set_dynamic_exposure")?,
            cpu_apply_packed_f32: bridge.symbol_str("bsw_ocio_cpu_apply_packed_f32")?,
        }
    };

    // Verify loaded OpenColorIO major.minor version is 2.6.x.
    // SAFETY: `api.version` returns a static NUL-terminated ASCII string from libOpenColorIO.
    let ver_ptr = unsafe { (api.version)() };
    let ver_str = if ver_ptr.is_null() {
        String::new()
    } else {
        // SAFETY: `ver_ptr` is non-null and NUL-terminated.
        unsafe { CStr::from_ptr(ver_ptr) }.to_string_lossy().into_owned()
    };
    #[cfg(target_os = "linux")]
    // SAFETY: The bridge forwards this argument-free query to OCIO::GetVersionHex.
    let version_hex = Some(unsafe { (api.version_hex)() });
    #[cfg(not(target_os = "linux"))]
    let version_hex = None;
    validate_runtime_version(ver_str, version_hex)?;

    Ok(OcioBridge {
        bin_dir,
        _libs: libs,
        api,
    })
}

fn validate_runtime_version(version: String, hex: Option<i32>) -> Result<(), OcioNativeError> {
    let mut parts = version.split('.');
    let major = parts.next().and_then(|s| s.parse::<u32>().ok());
    let minor = parts.next().and_then(|s| s.parse::<u32>().ok());
    if major != Some(EXPECTED_OCIO_MAJOR) || minor != Some(EXPECTED_OCIO_MINOR) {
        return Err(OcioNativeError::UnsupportedVersion { actual: version });
    }
    if let Some(hex) = hex {
        let [major, minor, patch, _] = hex.to_be_bytes();
        if version.split('-').next() != Some(&format!("{major}.{minor}.{patch}")) {
            return Err(OcioNativeError::UnsupportedVersion {
                actual: format!("{version} (GetVersionHex=0x{hex:08x})"),
            });
        }
    }
    Ok(())
}

fn global_bridge() -> Result<&'static OcioBridge, OcioNativeError> {
    match OCIO_BRIDGE.get_or_init(load_bridge) {
        Ok(b) => Ok(b),
        Err(e) => Err(e.clone()),
    }
}

fn read_last_error(bridge: &OcioBridge) -> String {
    // SAFETY: `bsw_ocio_last_error` returns a thread-local NUL-terminated C string pointer.
    let ptr = unsafe { (bridge.api.last_error)() };
    if ptr.is_null() {
        return "unknown OpenColorIO error".to_string();
    }
    // SAFETY: `ptr` is non-null and NUL-terminated for the current thread until the next call.
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
}

fn check_status(bridge: &OcioBridge, status: i32) -> Result<(), OcioNativeError> {
    match status {
        BSW_OCIO_OK => Ok(()),
        BSW_OCIO_ERR_INVALID_ARG => Err(OcioNativeError::InvalidArgument(read_last_error(bridge))),
        BSW_OCIO_ERR_MISSING_FILE => Err(OcioNativeError::MissingFile(read_last_error(bridge))),
        BSW_OCIO_ERR_OCIO => Err(OcioNativeError::Ocio(read_last_error(bridge))),
        _ => Err(OcioNativeError::Internal(read_last_error(bridge))),
    }
}

fn to_cstring(label: &str, value: &str) -> Result<CString, OcioNativeError> {
    if value.is_empty() || value.chars().any(|c| c.is_control()) {
        return Err(OcioNativeError::InvalidArgument(format!(
            "{label} must be non-empty and free of control characters"
        )));
    }
    CString::new(value)
        .map_err(|_| OcioNativeError::InvalidArgument(format!("{label} contains NUL byte")))
}

fn validate_path_for_ffi(path: &Path) -> Result<CString, OcioNativeError> {
    let raw = path.to_str().ok_or_else(|| {
        OcioNativeError::InvalidArgument("path is not valid UTF-8".to_string())
    })?;
    if raw.is_empty() || raw.len() > 4096 || raw.chars().any(|c| c.is_control()) {
        return Err(OcioNativeError::InvalidArgument(
            "path is empty, exceeds 4096 bytes, or contains control characters".to_string(),
        ));
    }
    if raw.starts_with(r"\\") || raw.starts_with("//") {
        return Err(BoundaryError::UnsafePath(raw.to_string()).into());
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(BoundaryError::UnsafePath(raw.to_string()).into());
    }
    check_no_links(path)?;
    CString::new(raw)
        .map_err(|_| OcioNativeError::InvalidArgument("path contains interior NUL byte".to_string()))
}

fn cstr_to_owned(ptr: *const c_char) -> Result<String, OcioNativeError> {
    if ptr.is_null() {
        return Err(OcioNativeError::Internal(
            "OCIO bridge returned null string pointer".to_string(),
        ));
    }
    // SAFETY: Pointer returned by OCIO bridge is valid and NUL-terminated for the living object.
    Ok(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
}

/// Returns the loaded OpenColorIO runtime version string (e.g. `"2.6.0"`).
pub fn ocio_version() -> Result<String, OcioNativeError> {
    let bridge = global_bridge()?;
    // SAFETY: `version` returns a static NUL-terminated string.
    let ptr = unsafe { (bridge.api.version)() };
    cstr_to_owned(ptr)
}

/// Returns the loaded OpenColorIO version hex integer (e.g. `0x02060000`).
pub fn ocio_version_hex() -> Result<i32, OcioNativeError> {
    let bridge = global_bridge()?;
    // SAFETY: Pure version query.
    Ok(unsafe { (bridge.api.version_hex)() })
}

/// Returns the preloaded runtime binary directory resolved by `NativeLocator`.
pub fn loaded_bin_dir() -> Result<&'static Path, OcioNativeError> {
    Ok(global_bridge()?.bin_dir.as_path())
}

/// Owned handle to an OpenColorIO `ConstConfigRcPtr` (`!Send + !Sync`).
pub struct OcioConfig {
    raw: *mut BswOcioConfig,
    bridge: &'static OcioBridge,
    _not_send_sync: PhantomData<*mut ()>,
}

impl Drop for OcioConfig {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was allocated by `bsw_ocio_config_*` and has not been freed.
            unsafe { (self.bridge.api.config_destroy)(self.raw) };
            self.raw = null_mut();
        }
    }
}

impl fmt::Debug for OcioConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OcioConfig")
            .field("raw", &self.raw)
            .finish()
    }
}

impl OcioConfig {
    /// Creates an empty raw OCIO config (`OCIO::Config::CreateRaw()`), useful for standalone transforms.
    pub fn create_raw() -> Result<Self, OcioNativeError> {
        let bridge = global_bridge()?;
        let mut raw: *mut BswOcioConfig = null_mut();
        // SAFETY: `raw` is a valid out-pointer.
        let status = unsafe { (bridge.api.config_create_raw)(&mut raw) };
        check_status(bridge, status)?;
        Ok(Self {
            raw,
            bridge,
            _not_send_sync: PhantomData,
        })
    }

    /// Loads an OpenColorIO built-in configuration (e.g. `ocio://studio-config-v5.0.0_aces-v2.1_ocio-v2.6`).
    pub fn from_builtin(name: &str) -> Result<Self, OcioNativeError> {
        let bridge = global_bridge()?;
        let c_name = to_cstring("builtin config name", name)?;
        let mut raw: *mut BswOcioConfig = null_mut();
        // SAFETY: `c_name` is NUL-terminated and `raw` is a valid out-pointer.
        let status = unsafe { (bridge.api.config_from_builtin)(c_name.as_ptr(), &mut raw) };
        check_status(bridge, status)?;
        Ok(Self {
            raw,
            bridge,
            _not_send_sync: PhantomData,
        })
    }

    /// Loads an OpenColorIO configuration from a validated bounded `.ocio` / `.ocioz` path.
    pub fn from_file(path: &Path) -> Result<Self, OcioNativeError> {
        let bridge = global_bridge()?;
        let c_path = validate_path_for_ffi(path)?;
        let mut raw: *mut BswOcioConfig = null_mut();
        // SAFETY: `c_path` is NUL-terminated and `raw` is a valid out-pointer.
        let status = unsafe { (bridge.api.config_from_file)(c_path.as_ptr(), &mut raw) };
        check_status(bridge, status)?;
        Ok(Self {
            raw,
            bridge,
            _not_send_sync: PhantomData,
        })
    }

    /// Loads an OpenColorIO configuration strictly from a safe relative path under `root`.
    pub fn from_relative_file(root: &Path, rel_path: &str) -> Result<Self, OcioNativeError> {
        validate_safe_rel_path(rel_path)?;
        let joined = root.join(rel_path);
        check_no_links(&joined)?;
        Self::from_file(&joined)
    }

    pub fn validate(&self) -> Result<(), OcioNativeError> {
        // SAFETY: `self.raw` is a valid `BswOcioConfig` handle owned by `self`.
        let status = unsafe { (self.bridge.api.config_validate)(self.raw) };
        check_status(self.bridge, status)
    }

    pub fn cache_id(&self) -> Result<String, OcioNativeError> {
        let mut ptr: *const c_char = std::ptr::null();
        // SAFETY: `self.raw` is valid and `ptr` is a valid out-pointer.
        let status = unsafe { (self.bridge.api.config_get_cache_id)(self.raw, &mut ptr) };
        check_status(self.bridge, status)?;
        cstr_to_owned(ptr)
    }

    pub fn num_color_spaces(&self) -> Result<usize, OcioNativeError> {
        let mut count: i32 = 0;
        // SAFETY: `self.raw` is valid and `count` is a valid out-pointer.
        let status = unsafe { (self.bridge.api.config_get_num_color_spaces)(self.raw, &mut count) };
        check_status(self.bridge, status)?;
        usize::try_from(count)
            .map_err(|_| OcioNativeError::Internal(format!("negative color space count {count}")))
    }

    pub fn color_space_name(&self, index: usize) -> Result<String, OcioNativeError> {
        let idx = i32::try_from(index)
            .map_err(|_| OcioNativeError::InvalidArgument("color space index overflow".into()))?;
        let mut ptr: *const c_char = std::ptr::null();
        // SAFETY: `self.raw` is valid; index bounds are checked by the C bridge.
        let status =
            unsafe { (self.bridge.api.config_get_color_space_name)(self.raw, idx, &mut ptr) };
        check_status(self.bridge, status)?;
        cstr_to_owned(ptr)
    }

    pub fn color_spaces(&self) -> Result<Vec<String>, OcioNativeError> {
        let n = self.num_color_spaces()?;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(self.color_space_name(i)?);
        }
        Ok(out)
    }

    pub fn num_displays(&self) -> Result<usize, OcioNativeError> {
        let mut count: i32 = 0;
        // SAFETY: `self.raw` is valid.
        let status = unsafe { (self.bridge.api.config_get_num_displays)(self.raw, &mut count) };
        check_status(self.bridge, status)?;
        usize::try_from(count)
            .map_err(|_| OcioNativeError::Internal(format!("negative display count {count}")))
    }

    pub fn display_name(&self, index: usize) -> Result<String, OcioNativeError> {
        let idx = i32::try_from(index)
            .map_err(|_| OcioNativeError::InvalidArgument("display index overflow".into()))?;
        let mut ptr: *const c_char = std::ptr::null();
        // SAFETY: `self.raw` is valid; index bounds are checked by the C bridge.
        let status = unsafe { (self.bridge.api.config_get_display_name)(self.raw, idx, &mut ptr) };
        check_status(self.bridge, status)?;
        cstr_to_owned(ptr)
    }

    pub fn displays(&self) -> Result<Vec<String>, OcioNativeError> {
        let n = self.num_displays()?;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(self.display_name(i)?);
        }
        Ok(out)
    }

    pub fn default_display(&self) -> Result<String, OcioNativeError> {
        let mut ptr: *const c_char = std::ptr::null();
        // SAFETY: `self.raw` is valid.
        let status = unsafe { (self.bridge.api.config_get_default_display)(self.raw, &mut ptr) };
        check_status(self.bridge, status)?;
        cstr_to_owned(ptr)
    }

    pub fn num_views(&self, display: &str) -> Result<usize, OcioNativeError> {
        let c_disp = to_cstring("display", display)?;
        let mut count: i32 = 0;
        // SAFETY: `self.raw` and `c_disp` are valid.
        let status =
            unsafe { (self.bridge.api.config_get_num_views)(self.raw, c_disp.as_ptr(), &mut count) };
        check_status(self.bridge, status)?;
        usize::try_from(count)
            .map_err(|_| OcioNativeError::Internal(format!("negative view count {count}")))
    }

    pub fn view_name(&self, display: &str, index: usize) -> Result<String, OcioNativeError> {
        let c_disp = to_cstring("display", display)?;
        let idx = i32::try_from(index)
            .map_err(|_| OcioNativeError::InvalidArgument("view index overflow".into()))?;
        let mut ptr: *const c_char = std::ptr::null();
        // SAFETY: `self.raw` and `c_disp` are valid.
        let status = unsafe {
            (self.bridge.api.config_get_view_name)(self.raw, c_disp.as_ptr(), idx, &mut ptr)
        };
        check_status(self.bridge, status)?;
        cstr_to_owned(ptr)
    }

    pub fn views(&self, display: &str) -> Result<Vec<String>, OcioNativeError> {
        let n = self.num_views(display)?;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(self.view_name(display, i)?);
        }
        Ok(out)
    }

    pub fn default_view(&self, display: &str) -> Result<String, OcioNativeError> {
        let c_disp = to_cstring("display", display)?;
        let mut ptr: *const c_char = std::ptr::null();
        // SAFETY: `self.raw` and `c_disp` are valid.
        let status = unsafe {
            (self.bridge.api.config_get_default_view)(self.raw, c_disp.as_ptr(), &mut ptr)
        };
        check_status(self.bridge, status)?;
        cstr_to_owned(ptr)
    }

    pub fn processor_colorspace(&self, src: &str, dst: &str) -> Result<OcioProcessor, OcioNativeError> {
        let c_src = to_cstring("src color space", src)?;
        let c_dst = to_cstring("dst color space", dst)?;
        let mut raw: *mut BswOcioProcessor = null_mut();
        // SAFETY: `self.raw`, `c_src`, `c_dst`, and `raw` are valid.
        let status = unsafe {
            (self.bridge.api.get_processor_colorspace)(
                self.raw,
                c_src.as_ptr(),
                c_dst.as_ptr(),
                &mut raw,
            )
        };
        check_status(self.bridge, status)?;
        Ok(OcioProcessor {
            raw,
            bridge: self.bridge,
            _not_send_sync: PhantomData,
        })
    }

    pub fn processor_display_view(
        &self,
        src: &str,
        display: &str,
        view: &str,
        direction: TransformDirection,
    ) -> Result<OcioProcessor, OcioNativeError> {
        let c_src = to_cstring("src color space", src)?;
        let c_disp = to_cstring("display", display)?;
        let c_view = to_cstring("view", view)?;
        let mut raw: *mut BswOcioProcessor = null_mut();
        // SAFETY: `self.raw` and all C string arguments are valid NUL-terminated strings.
        let status = unsafe {
            (self.bridge.api.get_processor_display_view)(
                self.raw,
                c_src.as_ptr(),
                c_disp.as_ptr(),
                c_view.as_ptr(),
                direction as i32,
                &mut raw,
            )
        };
        check_status(self.bridge, status)?;
        Ok(OcioProcessor {
            raw,
            bridge: self.bridge,
            _not_send_sync: PhantomData,
        })
    }

    pub fn processor_file_transform(
        &self,
        lut_path: &Path,
        cccid: Option<&str>,
        interpolation: LutInterpolation,
        direction: TransformDirection,
    ) -> Result<OcioProcessor, OcioNativeError> {
        let c_path = validate_path_for_ffi(lut_path)?;
        let c_cccid = match cccid {
            Some(id) if !id.is_empty() => Some(to_cstring("cccid", id)?),
            _ => None,
        };
        let cccid_ptr = c_cccid.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
        let mut raw: *mut BswOcioProcessor = null_mut();
        // SAFETY: `self.raw` and `c_path` are valid; `cccid_ptr` is either null or NUL-terminated.
        let status = unsafe {
            (self.bridge.api.get_processor_file_transform)(
                self.raw,
                c_path.as_ptr(),
                cccid_ptr,
                interpolation as i32,
                direction as i32,
                &mut raw,
            )
        };
        check_status(self.bridge, status)?;
        Ok(OcioProcessor {
            raw,
            bridge: self.bridge,
            _not_send_sync: PhantomData,
        })
    }

    pub fn processor_relative_file_transform(
        &self,
        root: &Path,
        rel_lut_path: &str,
        cccid: Option<&str>,
        interpolation: LutInterpolation,
        direction: TransformDirection,
    ) -> Result<OcioProcessor, OcioNativeError> {
        validate_safe_rel_path(rel_lut_path)?;
        let joined = root.join(rel_lut_path);
        check_no_links(&joined)?;
        self.processor_file_transform(&joined, cccid, interpolation, direction)
    }

    pub fn processor_exposure_contrast(
        &self,
        params: ExposureContrastParams,
    ) -> Result<OcioProcessor, OcioNativeError> {
        if !params.exposure.is_finite()
            || !params.contrast.is_finite()
            || !params.gamma.is_finite()
            || !params.pivot.is_finite()
            || params.pivot <= 0.0
        {
            return Err(OcioNativeError::InvalidArgument(
                "ExposureContrastParams must be finite with positive pivot".to_string(),
            ));
        }
        let mut raw: *mut BswOcioProcessor = null_mut();
        // SAFETY: `self.raw` and `raw` are valid pointers.
        let status = unsafe {
            (self.bridge.api.get_processor_exposure_contrast)(
                self.raw,
                params.style as i32,
                params.exposure,
                params.contrast,
                params.gamma,
                params.pivot,
                i32::from(params.exposure_dynamic),
                i32::from(params.contrast_dynamic),
                i32::from(params.gamma_dynamic),
                params.direction as i32,
                &mut raw,
            )
        };
        check_status(self.bridge, status)?;
        Ok(OcioProcessor {
            raw,
            bridge: self.bridge,
            _not_send_sync: PhantomData,
        })
    }
}

/// Owned handle to an OpenColorIO `ConstProcessorRcPtr` (`!Send + !Sync`).
pub struct OcioProcessor {
    raw: *mut BswOcioProcessor,
    bridge: &'static OcioBridge,
    _not_send_sync: PhantomData<*mut ()>,
}

impl Drop for OcioProcessor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was allocated by `bsw_ocio_config_get_processor_*`.
            unsafe { (self.bridge.api.processor_destroy)(self.raw) };
            self.raw = null_mut();
        }
    }
}

impl fmt::Debug for OcioProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OcioProcessor")
            .field("raw", &self.raw)
            .finish()
    }
}

impl OcioProcessor {
    pub fn default_cpu_processor(&self) -> Result<OcioCpuProcessor, OcioNativeError> {
        let mut raw: *mut BswOcioCpuProcessor = null_mut();
        // SAFETY: `self.raw` and `raw` are valid pointers.
        let status = unsafe { (self.bridge.api.processor_get_default_cpu)(self.raw, &mut raw) };
        check_status(self.bridge, status)?;
        Ok(OcioCpuProcessor {
            raw,
            bridge: self.bridge,
            _not_send_sync: PhantomData,
        })
    }
}

/// Owned handle to an OpenColorIO `ConstCPUProcessorRcPtr` (`!Send + !Sync`).
///
/// May hold mutable dynamic properties (e.g. dynamic exposure). Call [`Self::into_static`] to
/// verify `!is_dynamic()` and promote to a thread-safe [`OcioStaticCpuProcessor`].
pub struct OcioCpuProcessor {
    raw: *mut BswOcioCpuProcessor,
    bridge: &'static OcioBridge,
    _not_send_sync: PhantomData<*mut ()>,
}

impl Drop for OcioCpuProcessor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was allocated by `bsw_ocio_processor_get_default_cpu`.
            unsafe { (self.bridge.api.cpu_destroy)(self.raw) };
            self.raw = null_mut();
        }
    }
}

impl fmt::Debug for OcioCpuProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OcioCpuProcessor")
            .field("raw", &self.raw)
            .finish()
    }
}

impl OcioCpuProcessor {
    pub fn is_dynamic(&self) -> Result<bool, OcioNativeError> {
        cpu_bool_query(self.bridge, self.raw, self.bridge.api.cpu_is_dynamic)
    }

    pub fn is_noop(&self) -> Result<bool, OcioNativeError> {
        cpu_bool_query(self.bridge, self.raw, self.bridge.api.cpu_is_noop)
    }

    pub fn has_channel_crosstalk(&self) -> Result<bool, OcioNativeError> {
        cpu_bool_query(
            self.bridge,
            self.raw,
            self.bridge.api.cpu_has_channel_crosstalk,
        )
    }

    pub fn set_dynamic_exposure(&mut self, exposure: f64) -> Result<(), OcioNativeError> {
        if !exposure.is_finite() {
            return Err(OcioNativeError::InvalidArgument(
                "dynamic exposure must be finite".to_string(),
            ));
        }
        // SAFETY: `self.raw` is uniquely borrowed (`&mut self`).
        let status = unsafe { (self.bridge.api.cpu_set_dynamic_exposure)(self.raw, exposure) };
        check_status(self.bridge, status)
    }

    pub fn apply_rgba_f32(
        &self,
        width: u32,
        height: u32,
        pixels: &mut [[f32; 4]],
    ) -> Result<(), OcioNativeError> {
        apply_packed_f32_raw(
            self.bridge,
            self.raw,
            width,
            height,
            4,
            pixels.as_mut_ptr().cast::<f32>(),
            pixels.len(),
        )
    }

    pub fn apply_rgb_f32(
        &self,
        width: u32,
        height: u32,
        pixels: &mut [[f32; 3]],
    ) -> Result<(), OcioNativeError> {
        apply_packed_f32_raw(
            self.bridge,
            self.raw,
            width,
            height,
            3,
            pixels.as_mut_ptr().cast::<f32>(),
            pixels.len(),
        )
    }

    /// Promotes this CPU processor to a thread-safe [`OcioStaticCpuProcessor`] iff `!is_dynamic()`.
    pub fn into_static(self) -> Result<OcioStaticCpuProcessor, OcioNativeError> {
        if self.is_dynamic()? {
            return Err(OcioNativeError::DynamicProcessorNotThreadSafe);
        }
        let md = ManuallyDrop::new(self);
        Ok(OcioStaticCpuProcessor {
            raw: md.raw,
            bridge: md.bridge,
        })
    }
}

/// Immutable, non-dynamic OpenColorIO CPU processor (`!is_dynamic()` verified at construction).
///
/// Safe to share across threads (`Send + Sync`) for concurrent tile/image evaluation.
pub struct OcioStaticCpuProcessor {
    raw: *mut BswOcioCpuProcessor,
    bridge: &'static OcioBridge,
}

// SAFETY: Construction via `OcioCpuProcessor::into_static` verifies `!is_dynamic()`, meaning the
// underlying `OCIO::ConstCPUProcessorRcPtr` holds no mutable dynamic properties and its `apply()`
// path is documented thread-safe across concurrent worker threads.
unsafe impl Send for OcioStaticCpuProcessor {}
// SAFETY: Concurrent `&OcioStaticCpuProcessor` callers only invoke read-only queries and
// `CPUProcessor::apply()` on independent caller-owned pixel buffers.
unsafe impl Sync for OcioStaticCpuProcessor {}

impl Drop for OcioStaticCpuProcessor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was transferred from `OcioCpuProcessor` and has not been freed.
            unsafe { (self.bridge.api.cpu_destroy)(self.raw) };
            self.raw = null_mut();
        }
    }
}

impl fmt::Debug for OcioStaticCpuProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OcioStaticCpuProcessor")
            .field("raw", &self.raw)
            .finish()
    }
}

impl OcioStaticCpuProcessor {
    pub fn is_dynamic(&self) -> Result<bool, OcioNativeError> {
        cpu_bool_query(self.bridge, self.raw, self.bridge.api.cpu_is_dynamic)
    }

    pub fn is_noop(&self) -> Result<bool, OcioNativeError> {
        cpu_bool_query(self.bridge, self.raw, self.bridge.api.cpu_is_noop)
    }

    pub fn has_channel_crosstalk(&self) -> Result<bool, OcioNativeError> {
        cpu_bool_query(
            self.bridge,
            self.raw,
            self.bridge.api.cpu_has_channel_crosstalk,
        )
    }

    pub fn apply_rgba_f32(
        &self,
        width: u32,
        height: u32,
        pixels: &mut [[f32; 4]],
    ) -> Result<(), OcioNativeError> {
        apply_packed_f32_raw(
            self.bridge,
            self.raw,
            width,
            height,
            4,
            pixels.as_mut_ptr().cast::<f32>(),
            pixels.len(),
        )
    }

    pub fn apply_rgb_f32(
        &self,
        width: u32,
        height: u32,
        pixels: &mut [[f32; 3]],
    ) -> Result<(), OcioNativeError> {
        apply_packed_f32_raw(
            self.bridge,
            self.raw,
            width,
            height,
            3,
            pixels.as_mut_ptr().cast::<f32>(),
            pixels.len(),
        )
    }
}

fn cpu_bool_query(
    bridge: &OcioBridge,
    raw: *const BswOcioCpuProcessor,
    func: FnCpuBoolQuery,
) -> Result<bool, OcioNativeError> {
    let mut flag: i32 = 0;
    // SAFETY: `raw` is a valid `BswOcioCpuProcessor` and `flag` is a valid out-pointer.
    let status = unsafe { func(raw, &mut flag) };
    check_status(bridge, status)?;
    Ok(flag != 0)
}

fn apply_packed_f32_raw(
    bridge: &OcioBridge,
    raw: *const BswOcioCpuProcessor,
    width: u32,
    height: u32,
    channels: i32,
    data_ptr: *mut f32,
    supplied_pixels: usize,
) -> Result<(), OcioNativeError> {
    if width == 0 || height == 0 || width > MAX_IMAGE_WIDTH || height > MAX_IMAGE_HEIGHT {
        return Err(BoundaryError::InvalidDimensions(format!(
            "{width}x{height} out of bounds (1..={MAX_IMAGE_WIDTH})"
        ))
        .into());
    }
    let expected_pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| BoundaryError::InvalidDimensions("width * height overflow".into()))?;
    if expected_pixels > MAX_BUFFER_PIXELS || expected_pixels != supplied_pixels {
        return Err(BoundaryError::InvalidDimensions(format!(
            "pixel count {expected_pixels} != supplied {supplied_pixels} (or exceeds {MAX_BUFFER_PIXELS})"
        ))
        .into());
    }
    // SAFETY: `raw` is valid, `data_ptr` points to `expected_pixels * channels` `f32` elements
    // uniquely borrowed via `&mut [[f32; C]]`, and bounds were validated above.
    let status = unsafe {
        (bridge.api.cpu_apply_packed_f32)(
            raw,
            data_ptr,
            i64::from(width),
            i64::from(height),
            channels,
        )
    };
    check_status(bridge, status)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn rejects_incompatible_or_inconsistent_ocio_versions() {
        validate_runtime_version("2.6.0".into(), Some(0x02060000)).unwrap();
        validate_runtime_version("2.6.1".into(), Some(0x02060100)).unwrap();
        for (version, hex) in [
            ("2.5.0", 0x02050000),
            ("3.6.0", 0x03060000),
            ("2.6.0", 0x02050000),
            ("2.6.1", 0x02060000),
            ("2.6", 0x02060000),
            ("", 0),
        ] {
            let err = validate_runtime_version(version.into(), Some(hex)).unwrap_err();
            assert!(matches!(err, OcioNativeError::UnsupportedVersion { .. }));
            assert!(err.to_string().contains("expected 2.6.x"));
        }
    }
}
