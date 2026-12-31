//! Dynamic C-ABI wrapper for Intel Embree v4.5.0 (`Apache-2.0`) via `foundation::dynlib::DynLib`
//! and replaceable [`CpuRtAccel`] abstraction (`Embree4` vs built-in [`StudioBvh`]).

use std::ffi::{CStr, c_char, c_void};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use foundation::dynlib::{DynLib, DynLibError};
use foundation::native::{NativeError, NativeLib};
use gpu::compute_rt::{GpuRtTriangle, INVALID_ID, RtInstance, RtScene};

use crate::hair::CompactHairSegment;
use crate::math::{Ray, Vec3};
use crate::studio_bvh::{CompactTriangle, RichHitKind, StudioBvh, StudioBvhError};

/// Selectable CPU ray-tracing acceleration backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CpuRtBackend {
    /// Prefer Intel Embree 4.5.0 when staged/loadable, falling back cleanly to `BuiltinBvh`.
    #[default]
    Auto,
    /// Require Intel Embree 4.5.0 (`embree4.dll` / `libembree4`).
    Embree4,
    /// Use Broadsword's built-in Rust binned-SAH [`StudioBvh`].
    BuiltinBvh,
}

impl CpuRtBackend {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Embree4 => "embree4",
            Self::BuiltinBvh => "builtin_bvh",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "embree" | "embree4" => Ok(Self::Embree4),
            "bvh" | "builtin" | "builtin-bvh" | "studio-bvh" => Ok(Self::BuiltinBvh),
            other => Err(format!(
                "unknown --cpu-rt `{other}` (expected auto, embree, or bvh)"
            )),
        }
    }
}

/// Errors produced while discovering, loading, building, or querying Intel Embree 4.
#[derive(Debug)]
pub enum EmbreeError {
    MissingDirectory { path: PathBuf, reason: String },
    DynLib(DynLibError),
    NativeResolve(NativeError),
    DeviceCreationFailed(String),
    SceneCreationFailed,
    GeometryCreationFailed,
    BufferCreationFailed,
    InvalidInput(String),
    NonFiniteData(String),
    InvalidTriangleIndex {
        tri_index: usize,
        vertex_index: u32,
        vertex_count: usize,
    },
    BvhFallback(StudioBvhError),
}

impl fmt::Display for EmbreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDirectory { path, reason } => {
                write!(f, "Embree directory `{}` unavailable: {reason}", path.display())
            }
            Self::DynLib(e) => write!(f, "Embree dynamic library error: {e}"),
            Self::NativeResolve(e) => write!(f, "Embree native path error: {e}"),
            Self::DeviceCreationFailed(msg) => write!(f, "rtcNewDevice failed: {msg}"),
            Self::SceneCreationFailed => write!(f, "rtcNewScene returned null"),
            Self::GeometryCreationFailed => write!(f, "rtcNewGeometry returned null"),
            Self::BufferCreationFailed => write!(f, "rtcSetNewGeometryBuffer returned null"),
            Self::InvalidInput(msg) => write!(f, "invalid Embree input: {msg}"),
            Self::NonFiniteData(msg) => write!(f, "non-finite Embree geometry/transform data: {msg}"),
            Self::InvalidTriangleIndex {
                tri_index,
                vertex_index,
                vertex_count,
            } => write!(
                f,
                "invalid triangle index at tri {tri_index}: vertex index {vertex_index} >= vertex count {vertex_count}"
            ),
            Self::BvhFallback(e) => write!(f, "StudioBvh build error: {e}"),
        }
    }
}

impl std::error::Error for EmbreeError {}

impl From<DynLibError> for EmbreeError {
    fn from(err: DynLibError) -> Self {
        Self::DynLib(err)
    }
}

impl From<NativeError> for EmbreeError {
    fn from(err: NativeError) -> Self {
        Self::NativeResolve(err)
    }
}

// ---------- Exact Embree v4.5.0 C-ABI constants & structs (`embree4/rtcore*.h`) ----------

/// Embree 4 shared-library names tried in order inside each search directory.
///
/// Linux SDK installs ship the versioned soname (`libembree4.so.4`) and only sometimes the
/// unversioned development symlink, so the soname is preferred (matching the
/// `libOpenImageDenoise.so.2` / `.so` order in `mediaio::denoise`).
#[cfg(windows)]
pub const EMBREE_LIB_CANDIDATES: &[&str] = &["embree4.dll"];
/// Embree 4 shared-library names tried in order inside each search directory.
#[cfg(target_os = "linux")]
pub const EMBREE_LIB_CANDIDATES: &[&str] = &["libembree4.so.4", "libembree4.so"];
/// Embree 4 shared-library names tried in order inside each search directory.
#[cfg(target_os = "macos")]
pub const EMBREE_LIB_CANDIDATES: &[&str] = &["libembree4.4.dylib", "libembree4.dylib"];

/// Directories (relative to the SDK root) searched for [`EMBREE_LIB_CANDIDATES`], in order.
const EMBREE_SUBDIR_CANDIDATES: &[&str] = &["", "bin", "lib"];

/// Returns the Embree library file [`EmbreeApi::load_from_dir`] opens for `dir`: the first
/// [`EMBREE_LIB_CANDIDATES`] name present in `dir`, `dir/bin`, then `dir/lib`.
#[must_use]
pub fn embree_library_in_dir(dir: &Path) -> Option<PathBuf> {
    resolve_embree_lib_in_dir(dir).map(|(lib_dir, name)| lib_dir.join(name))
}

fn resolve_embree_lib_in_dir(dir: &Path) -> Option<(PathBuf, &'static str)> {
    for sub in EMBREE_SUBDIR_CANDIDATES {
        let candidate_dir = if sub.is_empty() {
            dir.to_path_buf()
        } else {
            dir.join(sub)
        };
        for &name in EMBREE_LIB_CANDIDATES {
            if candidate_dir.join(name).is_file() {
                return Some((candidate_dir, name));
            }
        }
    }
    None
}

const RTC_INVALID_GEOMETRY_ID: u32 = u32::MAX;
const RTC_GEOMETRY_TYPE_TRIANGLE: u32 = 0;
const RTC_GEOMETRY_TYPE_ROUND_LINEAR_CURVE: u32 = 16;
const RTC_GEOMETRY_TYPE_INSTANCE: u32 = 121;
const RTC_BUFFER_TYPE_INDEX: u32 = 0;
const RTC_BUFFER_TYPE_VERTEX: u32 = 1;
const RTC_BUFFER_TYPE_FLAGS: u32 = 32;
const RTC_FORMAT_UCHAR: u32 = 0x1001;
const RTC_FORMAT_UINT: u32 = 0x5001;
const RTC_FORMAT_UINT3: u32 = 0x5003;
const RTC_FORMAT_FLOAT3: u32 = 0x9003;
const RTC_FORMAT_FLOAT4: u32 = 0x9004;
const RTC_FORMAT_FLOAT3X4_ROW_MAJOR: u32 = 0x9134;
const RTC_BUILD_QUALITY_MEDIUM: u32 = 1;
const RTC_BUILD_QUALITY_HIGH: u32 = 2;
const RTC_BUILD_QUALITY_REFIT: u32 = 3;
const RTC_SCENE_FLAG_DYNAMIC: u32 = 1;
const RTC_SCENE_FLAG_ROBUST: u32 = 1 << 2;
const RTC_DEVICE_PROPERTY_VERSION: u32 = 0;

type RtcDevicePtr = *mut c_void;
type RtcScenePtr = *mut c_void;
type RtcGeometryPtr = *mut c_void;
type RtcErrorFn = Option<unsafe extern "C" fn(*mut c_void, u32, *const c_char)>;

/// Single ray matching `struct RTCRay` (`48` bytes, 16-byte aligned).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy)]
pub struct RtcRay {
    pub org_x: f32,
    pub org_y: f32,
    pub org_z: f32,
    pub tnear: f32,
    pub dir_x: f32,
    pub dir_y: f32,
    pub dir_z: f32,
    pub time: f32,
    pub tfar: f32,
    pub mask: u32,
    pub id: u32,
    pub flags: u32,
}

/// Single hit matching `struct RTCHit` (`48` bytes, 16-byte aligned, `RTC_GEOMETRY_INSTANCE_ARRAY` enabled in 4.5.0).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy)]
pub struct RtcHit {
    pub ng_x: f32,
    pub ng_y: f32,
    pub ng_z: f32,
    pub u: f32,
    pub v: f32,
    pub prim_id: u32,
    pub geom_id: u32,
    pub inst_id: [u32; 1],
    pub inst_prim_id: [u32; 1],
}

/// Combined ray + hit matching `struct RTCRayHit` (`96` bytes, 16-byte aligned).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy)]
pub struct RtcRayHit {
    pub ray: RtcRay,
    pub hit: RtcHit,
}

/// Bounds matching `struct RTCBounds` (`32` bytes, 16-byte aligned).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy)]
pub struct RtcBounds {
    pub lower_x: f32,
    pub lower_y: f32,
    pub lower_z: f32,
    pub align0: f32,
    pub upper_x: f32,
    pub upper_y: f32,
    pub upper_z: f32,
    pub align1: f32,
}

const _: () = {
    assert!(core::mem::size_of::<RtcRay>() == 48);
    assert!(core::mem::size_of::<RtcHit>() == 48);
    assert!(core::mem::size_of::<RtcRayHit>() == 96);
    assert!(core::mem::size_of::<RtcBounds>() == 32);
};

type FnRtcNewDevice = unsafe extern "C" fn(*const c_char) -> RtcDevicePtr;
type FnRtcReleaseDevice = unsafe extern "C" fn(RtcDevicePtr);
type FnRtcGetDeviceError = unsafe extern "C" fn(RtcDevicePtr) -> u32;
type FnRtcGetDeviceLastErrorMessage = unsafe extern "C" fn(RtcDevicePtr) -> *const c_char;
type FnRtcGetDeviceProperty = unsafe extern "C" fn(RtcDevicePtr, u32) -> isize;
type FnRtcSetDeviceErrorFunction = unsafe extern "C" fn(RtcDevicePtr, RtcErrorFn, *mut c_void);

type RtcMemoryMonitorFn = Option<unsafe extern "C" fn(*mut c_void, isize, bool) -> bool>;
type FnRtcSetDeviceMemoryMonitorFunction =
    unsafe extern "C" fn(RtcDevicePtr, RtcMemoryMonitorFn, *mut c_void);

type FnRtcNewScene = unsafe extern "C" fn(RtcDevicePtr) -> RtcScenePtr;
type FnRtcReleaseScene = unsafe extern "C" fn(RtcScenePtr);
type FnRtcCommitScene = unsafe extern "C" fn(RtcScenePtr);
type FnRtcSetSceneFlags = unsafe extern "C" fn(RtcScenePtr, u32);
type FnRtcSetSceneBuildQuality = unsafe extern "C" fn(RtcScenePtr, u32);
type FnRtcGetSceneBounds = unsafe extern "C" fn(RtcScenePtr, *mut RtcBounds);

type FnRtcNewGeometry = unsafe extern "C" fn(RtcDevicePtr, u32) -> RtcGeometryPtr;
type FnRtcReleaseGeometry = unsafe extern "C" fn(RtcGeometryPtr);
type FnRtcCommitGeometry = unsafe extern "C" fn(RtcGeometryPtr);
type FnRtcAttachGeometry = unsafe extern "C" fn(RtcScenePtr, RtcGeometryPtr) -> u32;
type FnRtcAttachGeometryByID = unsafe extern "C" fn(RtcScenePtr, RtcGeometryPtr, u32);

type FnRtcSetNewGeometryBuffer =
    unsafe extern "C" fn(RtcGeometryPtr, u32, u32, u32, usize, usize) -> *mut c_void;
type FnRtcSetSharedGeometryBuffer =
    unsafe extern "C" fn(RtcGeometryPtr, u32, u32, u32, *const c_void, usize, usize, usize);
type FnRtcSetGeometryBuildQuality = unsafe extern "C" fn(RtcGeometryPtr, u32);
type FnRtcUpdateGeometryBuffer = unsafe extern "C" fn(RtcGeometryPtr, u32, u32);
type FnRtcSetGeometryInstancedScene = unsafe extern "C" fn(RtcGeometryPtr, RtcScenePtr);
type FnRtcSetGeometryTransform =
    unsafe extern "C" fn(RtcGeometryPtr, u32, u32, *const c_void);

type FnRtcIntersect1 = unsafe extern "C" fn(RtcScenePtr, *mut RtcRayHit, *const c_void);
type FnRtcOccluded1 = unsafe extern "C" fn(RtcScenePtr, *mut RtcRay, *const c_void);

/// Adds up what Embree takes and gives back, in the counter that `counter` points to.
unsafe extern "C" fn count_memory(counter: *mut c_void, bytes: isize, _after: bool) -> bool {
    // SAFETY: `EmbreeDevice` gives its own counter here and outlives the device in it.
    unsafe { &*counter.cast::<AtomicIsize>() }.fetch_add(bytes, Ordering::Relaxed);
    true
}

unsafe extern "C" fn silent_embree_error_cb(_user_ptr: *mut c_void, _code: u32, _msg: *const c_char) {}

/// Dynamically loaded Intel Embree 4 C-ABI dispatch table.
pub struct EmbreeApi {
    _lib: DynLib,
    rtc_new_device: FnRtcNewDevice,
    rtc_release_device: FnRtcReleaseDevice,
    rtc_get_device_error: FnRtcGetDeviceError,
    rtc_get_device_last_error_message: FnRtcGetDeviceLastErrorMessage,
    rtc_get_device_property: FnRtcGetDeviceProperty,
    rtc_set_device_error_function: FnRtcSetDeviceErrorFunction,
    rtc_set_device_memory_monitor_function: FnRtcSetDeviceMemoryMonitorFunction,
    rtc_new_scene: FnRtcNewScene,
    rtc_release_scene: FnRtcReleaseScene,
    rtc_commit_scene: FnRtcCommitScene,
    rtc_set_scene_flags: FnRtcSetSceneFlags,
    rtc_set_scene_build_quality: FnRtcSetSceneBuildQuality,
    rtc_get_scene_bounds: FnRtcGetSceneBounds,
    rtc_new_geometry: FnRtcNewGeometry,
    rtc_release_geometry: FnRtcReleaseGeometry,
    rtc_commit_geometry: FnRtcCommitGeometry,
    rtc_attach_geometry: FnRtcAttachGeometry,
    rtc_attach_geometry_by_id: FnRtcAttachGeometryByID,
    rtc_set_new_geometry_buffer: FnRtcSetNewGeometryBuffer,
    rtc_set_shared_geometry_buffer: FnRtcSetSharedGeometryBuffer,
    rtc_set_geometry_build_quality: FnRtcSetGeometryBuildQuality,
    rtc_update_geometry_buffer: FnRtcUpdateGeometryBuffer,
    rtc_set_geometry_instanced_scene: FnRtcSetGeometryInstancedScene,
    rtc_set_geometry_transform: FnRtcSetGeometryTransform,
    rtc_intersect1: FnRtcIntersect1,
    rtc_occluded1: FnRtcOccluded1,
}

// SAFETY: All function pointers are immutable process-wide addresses from the loaded `embree4` shared library.
unsafe impl Send for EmbreeApi {}
// SAFETY: All loaded Embree C-ABI function pointers are safe to share across threads.
unsafe impl Sync for EmbreeApi {}

static SHARED_EMBREE_API: OnceLock<Arc<EmbreeApi>> = OnceLock::new();

impl EmbreeApi {
    /// Discovers Embree 4 via `FORGE_EMBREE_DIR`, `FORGE_NATIVE_ROOT`, or `forge.toml` (`native_embree_dir`).
    pub fn load_default() -> Result<Arc<Self>, EmbreeError> {
        if let Some(cached) = SHARED_EMBREE_API.get() {
            return Ok(Arc::clone(cached));
        }
        let dir = discover_embree_dir()?;
        let api = Self::load_from_dir(&dir)?;
        let _ = SHARED_EMBREE_API.set(Arc::clone(&api));
        Ok(api)
    }

    /// Loads the first [`EMBREE_LIB_CANDIDATES`] library found in `dir` (or `dir/bin`, `dir/lib`).
    pub fn load_from_dir(dir: &Path) -> Result<Arc<Self>, EmbreeError> {
        if dir.as_os_str().is_empty() || !dir.is_dir() {
            return Err(EmbreeError::MissingDirectory {
                path: dir.to_path_buf(),
                reason: "directory does not exist".into(),
            });
        }
        let Some((bin_dir, lib_name)) = resolve_embree_lib_in_dir(dir) else {
            return Err(EmbreeError::MissingDirectory {
                path: dir.to_path_buf(),
                reason: format!(
                    "missing any of {EMBREE_LIB_CANDIDATES:?} in directory, `bin/`, or `lib/`"
                ),
            });
        };

        let lib = DynLib::open_in_dir(&bin_dir, lib_name)?;
        // SAFETY: Symbol names and C-ABI function pointer types match `embree4/rtcore*.h` v4.5.0.
        unsafe {
            Ok(Arc::new(Self {
                rtc_new_device: lib.symbol_str("rtcNewDevice")?,
                rtc_release_device: lib.symbol_str("rtcReleaseDevice")?,
                rtc_get_device_error: lib.symbol_str("rtcGetDeviceError")?,
                rtc_get_device_last_error_message: lib.symbol_str("rtcGetDeviceLastErrorMessage")?,
                rtc_get_device_property: lib.symbol_str("rtcGetDeviceProperty")?,
                rtc_set_device_error_function: lib.symbol_str("rtcSetDeviceErrorFunction")?,
                rtc_set_device_memory_monitor_function: lib
                    .symbol_str("rtcSetDeviceMemoryMonitorFunction")?,
                rtc_new_scene: lib.symbol_str("rtcNewScene")?,
                rtc_release_scene: lib.symbol_str("rtcReleaseScene")?,
                rtc_commit_scene: lib.symbol_str("rtcCommitScene")?,
                rtc_set_scene_flags: lib.symbol_str("rtcSetSceneFlags")?,
                rtc_set_scene_build_quality: lib.symbol_str("rtcSetSceneBuildQuality")?,
                rtc_get_scene_bounds: lib.symbol_str("rtcGetSceneBounds")?,
                rtc_new_geometry: lib.symbol_str("rtcNewGeometry")?,
                rtc_release_geometry: lib.symbol_str("rtcReleaseGeometry")?,
                rtc_commit_geometry: lib.symbol_str("rtcCommitGeometry")?,
                rtc_attach_geometry: lib.symbol_str("rtcAttachGeometry")?,
                rtc_attach_geometry_by_id: lib.symbol_str("rtcAttachGeometryByID")?,
                rtc_set_new_geometry_buffer: lib.symbol_str("rtcSetNewGeometryBuffer")?,
                rtc_set_shared_geometry_buffer: lib.symbol_str("rtcSetSharedGeometryBuffer")?,
                rtc_set_geometry_build_quality: lib.symbol_str("rtcSetGeometryBuildQuality")?,
                rtc_update_geometry_buffer: lib.symbol_str("rtcUpdateGeometryBuffer")?,
                rtc_set_geometry_instanced_scene: lib.symbol_str("rtcSetGeometryInstancedScene")?,
                rtc_set_geometry_transform: lib.symbol_str("rtcSetGeometryTransform")?,
                rtc_intersect1: lib.symbol_str("rtcIntersect1")?,
                rtc_occluded1: lib.symbol_str("rtcOccluded1")?,
                _lib: lib,
            }))
        }
    }

    #[must_use]
    pub fn library_path(&self) -> &Path {
        self._lib.path()
    }
}

fn discover_embree_dir() -> Result<PathBuf, EmbreeError> {
    Ok(foundation::native::resolve_from_manifest_or_cwd(
        NativeLib::Embree,
        option_env!("CARGO_MANIFEST_DIR"),
    )?)
}

/// Owned `RTCDevice` handle with automatic `rtcReleaseDevice` on drop.
pub struct EmbreeDevice {
    api: Arc<EmbreeApi>,
    raw: RtcDevicePtr,
    memory: Box<AtomicIsize>,
}

// SAFETY: `RTCDevice` is thread-safe across Embree API calls and released once in `Drop`.
unsafe impl Send for EmbreeDevice {}
// SAFETY: `RTCDevice` supports concurrent immutable/API queries across threads.
unsafe impl Sync for EmbreeDevice {}

impl EmbreeDevice {
    pub fn new(api: Arc<EmbreeApi>) -> Result<Arc<Self>, EmbreeError> {
        Self::with_config(api, c"")
    }

    /// `config` as Embree documents it for `rtcNewDevice`, for example `threads=1`.
    pub fn with_config(api: Arc<EmbreeApi>, config: &CStr) -> Result<Arc<Self>, EmbreeError> {
        // SAFETY: the text ends in a zero and is only read during the call; null is checked immediately.
        let raw = unsafe { (api.rtc_new_device)(config.as_ptr()) };
        if raw.is_null() {
            // SAFETY: `rtcGetDeviceLastErrorMessage(null)` returns static error string if creation failed.
            let msg_ptr = unsafe { (api.rtc_get_device_last_error_message)(core::ptr::null_mut()) };
            let msg = if msg_ptr.is_null() {
                // SAFETY: `rtcGetDeviceError(null)` reads thread-local error code.
                format!("error code {}", unsafe { (api.rtc_get_device_error)(core::ptr::null_mut()) })
            } else {
                // SAFETY: Embree returns a valid NUL-terminated error message.
                unsafe { CStr::from_ptr(msg_ptr) }
                    .to_string_lossy()
                    .into_owned()
            };
            return Err(EmbreeError::DeviceCreationFailed(msg));
        }
        // SAFETY: `raw` is a valid non-null `RTCDevice`.
        unsafe {
            (api.rtc_set_device_error_function)(raw, Some(silent_embree_error_cb), core::ptr::null_mut());
        }
        let memory = Box::new(AtomicIsize::new(0));
        let counter = core::ptr::from_ref(&*memory).cast_mut().cast::<c_void>();
        // SAFETY: the counter stays where it is until this device is released, see `Drop`.
        unsafe { (api.rtc_set_device_memory_monitor_function)(raw, Some(count_memory), counter) };
        Ok(Arc::new(Self { api, raw, memory }))
    }

    /// How many bytes Embree holds for everything made with this device.
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.memory.load(Ordering::Relaxed).max(0) as usize
    }

    #[must_use]
    pub fn version(&self) -> isize {
        // SAFETY: `self.raw` is an active `RTCDevice`.
        unsafe { (self.api.rtc_get_device_property)(self.raw, RTC_DEVICE_PROPERTY_VERSION) }
    }

    #[must_use]
    pub fn api(&self) -> &Arc<EmbreeApi> {
        &self.api
    }
}

impl Drop for EmbreeDevice {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was created by `rtcNewDevice` and has not been released.
            unsafe {
                (self.api.rtc_release_device)(self.raw);
            }
            self.raw = core::ptr::null_mut();
        }
    }
}

/// Hit result returned by [`EmbreeScene::intersect1`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmbreeHit {
    pub t: f32,
    pub u: f32,
    pub v: f32,
    pub ng: [f32; 3],
    pub prim_id: u32,
    pub geom_id: u32,
    pub inst_id: u32,
}

/// Owned `RTCScene` wrapping triangles and/or `RTC_GEOMETRY_TYPE_INSTANCE` sub-scenes.
pub struct EmbreeScene {
    device: Arc<EmbreeDevice>,
    raw: RtcScenePtr,
    committed: bool,
    prototypes: Vec<Arc<EmbreeScene>>,
    shared_buffers: Vec<Vec<[f32; 3]>>,
    shared_index_buffers: Vec<Vec<[u32; 3]>>,
    bending: Vec<BendingMesh>,
}

struct BendingMesh {
    geometry: RtcGeometryPtr,
    vertices: *mut [f32; 3],
    count: usize,
}

// SAFETY: Committed `RTCScene` queries (`rtcIntersect1`, `rtcOccluded1`) are thread-safe in Embree 4.
unsafe impl Send for EmbreeScene {}
// SAFETY: Committed `RTCScene` ray queries are thread-safe for shared concurrent access.
unsafe impl Sync for EmbreeScene {}

impl EmbreeScene {
    pub fn new(device: Arc<EmbreeDevice>) -> Result<Self, EmbreeError> {
        // SAFETY: `device.raw` is a valid active `RTCDevice`.
        let raw = unsafe { (device.api.rtc_new_scene)(device.raw) };
        if raw.is_null() {
            return Err(EmbreeError::SceneCreationFailed);
        }
        // SAFETY: `raw` is a valid non-null `RTCScene`.
        unsafe {
            (device.api.rtc_set_scene_flags)(raw, RTC_SCENE_FLAG_ROBUST);
            (device.api.rtc_set_scene_build_quality)(raw, RTC_BUILD_QUALITY_HIGH);
        }
        Ok(Self {
            device,
            raw,
            committed: false,
            prototypes: Vec::new(),
            shared_buffers: Vec::new(),
            shared_index_buffers: Vec::new(),
            bending: Vec::new(),
        })
    }

    /// Keeps the tree so that [`Self::refit`] can move what is in it. To be called before anything is added.
    pub fn set_bending(&mut self) {
        // SAFETY: `self.raw` is a valid scene without geometry.
        unsafe {
            (self.device.api.rtc_set_scene_flags)(self.raw, RTC_SCENE_FLAG_ROBUST | RTC_SCENE_FLAG_DYNAMIC);
            (self.device.api.rtc_set_scene_build_quality)(self.raw, RTC_BUILD_QUALITY_MEDIUM);
        }
    }

    /// Adds triangles whose corners [`Self::refit`] may move later.
    pub fn add_bending_mesh(
        &mut self,
        vertices: &[[f32; 3]],
        indices: &[[u32; 3]],
    ) -> Result<(), EmbreeError> {
        self.add_triangles(vertices, indices, true).map(|_| ())
    }

    /// Moves the corners of the bending mesh `which`, in the order they were added, and fits the tree to them.
    pub fn refit(&mut self, which: usize, vertices: &[[f32; 3]]) -> Result<(), EmbreeError> {
        let Some(mesh) = self.bending.get(which).filter(|mesh| mesh.count == vertices.len()) else {
            return Err(EmbreeError::InvalidInput("no bending mesh with so many vertices".into()));
        };
        let api = &self.device.api;
        // SAFETY: the buffer belongs to the geometry, which this scene keeps, and holds `count` corners.
        unsafe {
            core::ptr::copy_nonoverlapping(vertices.as_ptr(), mesh.vertices, vertices.len());
            (api.rtc_set_geometry_build_quality)(mesh.geometry, RTC_BUILD_QUALITY_REFIT);
            (api.rtc_update_geometry_buffer)(mesh.geometry, RTC_BUFFER_TYPE_VERTEX, 0);
            (api.rtc_commit_geometry)(mesh.geometry);
        }
        self.commit()
    }

    /// Adds hair as Embree's round lines: a cone between each two points and a ball at each.
    pub fn add_hair(&mut self, segments: &[CompactHairSegment]) -> Result<u32, EmbreeError> {
        if segments.is_empty() {
            return Err(EmbreeError::InvalidInput("no hair".into()));
        }
        let api = &self.device.api;
        // SAFETY: the device is valid; every buffer is checked and filled as long as it was asked for.
        unsafe {
            let geom = (api.rtc_new_geometry)(self.device.raw, RTC_GEOMETRY_TYPE_ROUND_LINEAR_CURVE);
            if geom.is_null() {
                return Err(EmbreeError::GeometryCreationFailed);
            }
            let buffer = |kind, format, size, count| {
                (api.rtc_set_new_geometry_buffer)(geom, kind, 0, format, size, count)
            };
            let points = buffer(RTC_BUFFER_TYPE_VERTEX, RTC_FORMAT_FLOAT4, 16, segments.len() * 2).cast::<[f32; 4]>();
            let starts = buffer(RTC_BUFFER_TYPE_INDEX, RTC_FORMAT_UINT, 4, segments.len()).cast::<u32>();
            let flags = buffer(RTC_BUFFER_TYPE_FLAGS, RTC_FORMAT_UCHAR, 1, segments.len()).cast::<u8>();
            if points.is_null() || starts.is_null() || flags.is_null() {
                (api.rtc_release_geometry)(geom);
                return Err(EmbreeError::BufferCreationFailed);
            }
            for (i, s) in segments.iter().enumerate() {
                points.add(2 * i).write([s.p0[0], s.p0[1], s.p0[2], s.r0]);
                points.add(2 * i + 1).write([s.p1[0], s.p1[1], s.p1[2], s.r1]);
                starts.add(i).write(2 * i as u32);
                flags.add(i).write(0);
            }
            (api.rtc_commit_geometry)(geom);
            let id = (api.rtc_attach_geometry)(self.raw, geom);
            (api.rtc_release_geometry)(geom);
            self.committed = false;
            Ok(id)
        }
    }

    pub fn set_build_quality_medium(&mut self) {
        // SAFETY: `self.raw` is an active uncommitted/active `RTCScene`.
        unsafe {
            (self.device.api.rtc_set_scene_build_quality)(self.raw, RTC_BUILD_QUALITY_MEDIUM);
        }
    }

    /// Validates vertices & indices and uploads a triangle mesh via `rtcSetNewGeometryBuffer`.
    pub fn add_triangle_mesh(
        &mut self,
        vertices: &[[f32; 3]],
        indices: &[[u32; 3]],
    ) -> Result<u32, EmbreeError> {
        self.add_triangles(vertices, indices, false)
    }

    fn add_triangles(
        &mut self,
        vertices: &[[f32; 3]],
        indices: &[[u32; 3]],
        bending: bool,
    ) -> Result<u32, EmbreeError> {
        validate_triangle_mesh(vertices, indices)?;
        let api = &self.device.api;
        // SAFETY: `self.device.raw` is valid.
        let geom = unsafe { (api.rtc_new_geometry)(self.device.raw, RTC_GEOMETRY_TYPE_TRIANGLE) };
        if geom.is_null() {
            return Err(EmbreeError::GeometryCreationFailed);
        }
        // SAFETY: Buffers are allocated by Embree with required SIMD over-read padding.
        let v_ptr = unsafe {
            (api.rtc_set_new_geometry_buffer)(
                geom,
                RTC_BUFFER_TYPE_VERTEX,
                0,
                RTC_FORMAT_FLOAT3,
                core::mem::size_of::<[f32; 3]>(),
                vertices.len(),
            )
        }
        .cast::<[f32; 3]>();
        // SAFETY: `geom` is a valid newly created triangle geometry and `indices.len()` matches `RTC_FORMAT_UINT3`.
        let i_ptr = unsafe {
            (api.rtc_set_new_geometry_buffer)(
                geom,
                RTC_BUFFER_TYPE_INDEX,
                0,
                RTC_FORMAT_UINT3,
                core::mem::size_of::<[u32; 3]>(),
                indices.len(),
            )
        }
        .cast::<[u32; 3]>();
        if v_ptr.is_null() || i_ptr.is_null() {
            // SAFETY: Release geometry on buffer failure before returning error.
            unsafe { (api.rtc_release_geometry)(geom) };
            return Err(EmbreeError::BufferCreationFailed);
        }
        // SAFETY: `v_ptr` and `i_ptr` are valid non-overlapping buffers sized for `vertices.len()` and `indices.len()`.
        unsafe {
            core::ptr::copy_nonoverlapping(vertices.as_ptr(), v_ptr, vertices.len());
            core::ptr::copy_nonoverlapping(indices.as_ptr(), i_ptr, indices.len());
            (api.rtc_commit_geometry)(geom);
            let gid = (api.rtc_attach_geometry)(self.raw, geom);
            // The scene keeps the geometry as long as it lives.
            (api.rtc_release_geometry)(geom);
            if bending {
                self.bending.push(BendingMesh {
                    geometry: geom,
                    vertices: v_ptr,
                    count: vertices.len(),
                });
            }
            self.committed = false;
            Ok(gid)
        }
    }

    /// Validates and binds caller-owned padded buffers via `rtcSetSharedGeometryBuffer`.
    pub fn add_triangle_mesh_shared(
        &mut self,
        vertices: Vec<[f32; 3]>,
        indices: Vec<[u32; 3]>,
    ) -> Result<u32, EmbreeError> {
        validate_triangle_mesh(&vertices, &indices)?;
        // Embree requires >= 16 bytes past the last vertex element for SSE/AVX loads; append one padding vertex.
        let mut padded_verts = vertices;
        let used_verts = padded_verts.len();
        padded_verts.push([0.0, 0.0, 0.0]);

        let api = &self.device.api;
        // SAFETY: `self.device.raw` is valid.
        let geom = unsafe { (api.rtc_new_geometry)(self.device.raw, RTC_GEOMETRY_TYPE_TRIANGLE) };
        if geom.is_null() {
            return Err(EmbreeError::GeometryCreationFailed);
        }
        // SAFETY: `padded_verts` and `indices` are kept alive inside `self.shared_*` for the scene's lifetime.
        let gid = unsafe {
            (api.rtc_set_shared_geometry_buffer)(
                geom,
                RTC_BUFFER_TYPE_VERTEX,
                0,
                RTC_FORMAT_FLOAT3,
                padded_verts.as_ptr().cast::<c_void>(),
                0,
                core::mem::size_of::<[f32; 3]>(),
                used_verts,
            );
            (api.rtc_set_shared_geometry_buffer)(
                geom,
                RTC_BUFFER_TYPE_INDEX,
                0,
                RTC_FORMAT_UINT3,
                indices.as_ptr().cast::<c_void>(),
                0,
                core::mem::size_of::<[u32; 3]>(),
                indices.len(),
            );
            (api.rtc_commit_geometry)(geom);
            let gid = (api.rtc_attach_geometry)(self.raw, geom);
            (api.rtc_release_geometry)(geom);
            gid
        };
        self.shared_buffers.push(padded_verts);
        self.shared_index_buffers.push(indices);
        self.committed = false;
        Ok(gid)
    }

    /// Attaches an instanced prototype [`EmbreeScene`] using a row-major `3x4` affine transform.
    pub fn add_instance(
        &mut self,
        proto: &Arc<EmbreeScene>,
        transform_row_major_3x4: &[f32; 12],
        explicit_geom_id: Option<u32>,
    ) -> Result<u32, EmbreeError> {
        if !proto.committed {
            return Err(EmbreeError::InvalidInput(
                "instanced prototype EmbreeScene must be committed first".into(),
            ));
        }
        if transform_row_major_3x4.iter().any(|v| !v.is_finite()) {
            return Err(EmbreeError::NonFiniteData(
                "instance transform contains NaN or Inf".into(),
            ));
        }
        let api = &self.device.api;
        // SAFETY: `self.device.raw` and `proto.raw` are valid active handles.
        let geom = unsafe { (api.rtc_new_geometry)(self.device.raw, RTC_GEOMETRY_TYPE_INSTANCE) };
        if geom.is_null() {
            return Err(EmbreeError::GeometryCreationFailed);
        }
        // SAFETY: `geom` and `proto.raw` are valid; `self.prototypes` retains `proto` for `self`'s lifetime.
        let gid = unsafe {
            (api.rtc_set_geometry_instanced_scene)(geom, proto.raw);
            (api.rtc_set_geometry_transform)(
                geom,
                0,
                RTC_FORMAT_FLOAT3X4_ROW_MAJOR,
                transform_row_major_3x4.as_ptr().cast::<c_void>(),
            );
            (api.rtc_commit_geometry)(geom);
            let id = match explicit_geom_id {
                Some(id) => {
                    (api.rtc_attach_geometry_by_id)(self.raw, geom, id);
                    id
                }
                None => (api.rtc_attach_geometry)(self.raw, geom),
            };
            (api.rtc_release_geometry)(geom);
            id
        };
        self.prototypes.push(Arc::clone(proto));
        self.committed = false;
        Ok(gid)
    }

    pub fn commit(&mut self) -> Result<(), EmbreeError> {
        // SAFETY: `self.raw` is a valid `RTCScene`.
        unsafe {
            (self.device.api.rtc_commit_scene)(self.raw);
        }
        self.committed = true;
        Ok(())
    }

    #[must_use]
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        if !self.committed {
            return None;
        }
        let mut b = RtcBounds {
            lower_x: 0.0,
            lower_y: 0.0,
            lower_z: 0.0,
            align0: 0.0,
            upper_x: 0.0,
            upper_y: 0.0,
            upper_z: 0.0,
            align1: 0.0,
        };
        // SAFETY: `self.raw` is committed and `b` is properly aligned.
        unsafe {
            (self.device.api.rtc_get_scene_bounds)(self.raw, &mut b);
        }
        Some(([b.lower_x, b.lower_y, b.lower_z], [b.upper_x, b.upper_y, b.upper_z]))
    }

    /// Closest-hit single-ray query rejecting NaN/Inf/zero-direction/negative-range rays safely.
    #[inline]
    #[must_use]
    pub fn intersect1(
        &self,
        origin: [f32; 3],
        dir: [f32; 3],
        t_min: f32,
        t_max: f32,
    ) -> Option<EmbreeHit> {
        if !self.committed || !valid_ray(origin, dir, t_min, t_max) {
            return None;
        }
        let mut rayhit = RtcRayHit {
            ray: RtcRay {
                org_x: origin[0],
                org_y: origin[1],
                org_z: origin[2],
                tnear: t_min,
                dir_x: dir[0],
                dir_y: dir[1],
                dir_z: dir[2],
                time: 0.0,
                tfar: t_max,
                mask: u32::MAX,
                id: 0,
                flags: 0,
            },
            hit: RtcHit {
                ng_x: 0.0,
                ng_y: 0.0,
                ng_z: 0.0,
                u: 0.0,
                v: 0.0,
                prim_id: RTC_INVALID_GEOMETRY_ID,
                geom_id: RTC_INVALID_GEOMETRY_ID,
                inst_id: [RTC_INVALID_GEOMETRY_ID],
                inst_prim_id: [RTC_INVALID_GEOMETRY_ID],
            },
        };
        // SAFETY: `self.raw` is a committed thread-safe `RTCScene` and `rayhit` is 16-byte aligned.
        unsafe {
            (self.device.api.rtc_intersect1)(self.raw, &mut rayhit, core::ptr::null());
        }
        if rayhit.hit.geom_id == RTC_INVALID_GEOMETRY_ID {
            None
        } else {
            Some(EmbreeHit {
                t: rayhit.ray.tfar,
                u: rayhit.hit.u,
                v: rayhit.hit.v,
                ng: [rayhit.hit.ng_x, rayhit.hit.ng_y, rayhit.hit.ng_z],
                prim_id: rayhit.hit.prim_id,
                geom_id: rayhit.hit.geom_id,
                inst_id: rayhit.hit.inst_id[0],
            })
        }
    }

    /// Any-hit occlusion query rejecting NaN/Inf/invalid rays safely.
    #[inline]
    #[must_use]
    pub fn occluded1(&self, origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> bool {
        if !self.committed || !valid_ray(origin, dir, t_min, t_max) {
            return false;
        }
        let mut ray = RtcRay {
            org_x: origin[0],
            org_y: origin[1],
            org_z: origin[2],
            tnear: t_min,
            dir_x: dir[0],
            dir_y: dir[1],
            dir_z: dir[2],
            time: 0.0,
            tfar: t_max,
            mask: u32::MAX,
            id: 0,
            flags: 0,
        };
        // SAFETY: `self.raw` is a committed thread-safe `RTCScene` and `ray` is 16-byte aligned.
        unsafe {
            (self.device.api.rtc_occluded1)(self.raw, &mut ray, core::ptr::null());
        }
        ray.tfar.is_infinite() && ray.tfar.is_sign_negative()
    }
}

impl Drop for EmbreeScene {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was created by `rtcNewScene`; prototypes drop after `self.raw` is released.
            unsafe {
                (self.device.api.rtc_release_scene)(self.raw);
            }
            self.raw = core::ptr::null_mut();
        }
    }
}



#[inline]
pub(crate) fn valid_ray(origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> bool {
    origin[0].is_finite()
        && origin[1].is_finite()
        && origin[2].is_finite()
        && dir[0].is_finite()
        && dir[1].is_finite()
        && dir[2].is_finite()
        && t_min.is_finite()
        && t_max.is_finite()
        && t_min >= 0.0
        && t_max >= t_min
        && (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]) > 0.0
}

fn validate_triangle_mesh(vertices: &[[f32; 3]], indices: &[[u32; 3]]) -> Result<(), EmbreeError> {
    if vertices.is_empty() || indices.is_empty() {
        return Err(EmbreeError::InvalidInput(
            "triangle mesh must have non-empty vertices and indices".into(),
        ));
    }
    for (vi, v) in vertices.iter().enumerate() {
        if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
            return Err(EmbreeError::NonFiniteData(format!(
                "non-finite vertex at index {vi}"
            )));
        }
    }
    let v_count = vertices.len();
    for (ti, tri) in indices.iter().enumerate() {
        for &idx in tri {
            if (idx as usize) >= v_count {
                return Err(EmbreeError::InvalidTriangleIndex {
                    tri_index: ti,
                    vertex_index: idx,
                    vertex_count: v_count,
                });
            }
        }
    }
    Ok(())
}

// ---------- Replaceable CPU Ray-Tracing Backend Trait (`Embree4` vs `StudioBvh`) ----------

/// Unified ray-hit record returned by [`CpuRtAccel`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuRtHit {
    pub t: f32,
    pub u: f32,
    pub v: f32,
    pub tri_idx: u32,
    /// Instance index in `RtScene::instances`, or `u32::MAX` for uninstanced world triangles.
    pub inst_idx: u32,
}

/// Replaceable CPU ray-tracing acceleration backend (`Embree4` or built-in [`StudioBvh`]).
pub trait CpuRtAccel: Send + Sync {
    fn backend(&self) -> CpuRtBackend;
    fn backend_label(&self) -> &'static str;
    fn build_ms(&self) -> f64;
    fn blas_build_ms(&self) -> f64;
    fn tlas_build_ms(&self) -> f64;
    fn blas_count(&self) -> u32;
    fn instance_count(&self) -> u32;
    fn triangle_count(&self) -> usize;
    fn world_triangles(&self) -> Option<&[GpuRtTriangle]>;
    fn intersect_closest(&self, origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> Option<CpuRtHit>;
    fn occluded(&self, origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> bool;
}

/// Intel Embree v4.5.0 acceleration backend supporting both instanced BLAS/TLAS and flat scenes.
pub struct Embree4Accel {
    scene: EmbreeScene,
    build_ms: f64,
    blas_build_ms: f64,
    tlas_build_ms: f64,
    blas_count: u32,
    instance_count: u32,
    triangle_count: usize,
    has_instances: bool,
}

impl Embree4Accel {
    pub fn from_rt_scene(rt_scene: &RtScene, dir_override: Option<&Path>) -> Result<Self, EmbreeError> {
        let api = match dir_override {
            Some(dir) => EmbreeApi::load_from_dir(dir)?,
            None => EmbreeApi::load_default()?,
        };
        Self::with_device(rt_scene, EmbreeDevice::new(api)?)
    }

    pub fn with_device(rt_scene: &RtScene, device: Arc<EmbreeDevice>) -> Result<Self, EmbreeError> {
        let triangle_count = rt_scene.checked_triangle_count()
            .map_err(|e| EmbreeError::InvalidInput(e.to_string()))? as usize;
        if triangle_count == 0 {
            return Err(EmbreeError::InvalidInput(
                "scene contains zero triangles".into(),
            ));
        }

        if !rt_scene.instances.is_empty() && !rt_scene.prototypes.is_empty() {
            let t_blas = Instant::now();
            let mut proto_scenes = Vec::with_capacity(rt_scene.prototypes.len());
            for proto in &rt_scene.prototypes {
                let start = proto.tri_offset as usize;
                let end = start + (proto.tri_count as usize);
                let tris = rt_scene
                    .proto_triangles
                    .get(start..end)
                    .ok_or_else(|| EmbreeError::InvalidInput("prototype triangle range out of bounds".into()))?;
                let mut ps = EmbreeScene::new(Arc::clone(&device))?;
                if !tris.is_empty() {
                    let (verts, idxs) = pack_gpu_triangles(tris);
                    ps.add_triangle_mesh(&verts, &idxs)?;
                }
                ps.commit()?;
                proto_scenes.push(Arc::new(ps));
            }
            let blas_build_ms = t_blas.elapsed().as_secs_f64() * 1e3;

            let t_tlas = Instant::now();
            let mut top = EmbreeScene::new(Arc::clone(&device))?;
            for (inst_idx, inst) in rt_scene.instances.iter().enumerate() {
                let proto = proto_scenes
                    .get(inst.prototype_id as usize)
                    .ok_or_else(|| EmbreeError::InvalidInput("instance prototype_id out of bounds".into()))?;
                top.add_instance(proto, &inst.transform, Some(inst_idx as u32))?;
            }
            if !rt_scene.direct_triangles().is_empty() {
                let (verts, idxs) = pack_gpu_triangles(rt_scene.direct_triangles());
                let gid = top.add_triangle_mesh(&verts, &idxs)?;
                let _ = gid;
            }
            top.commit()?;
            let tlas_build_ms = t_tlas.elapsed().as_secs_f64() * 1e3;
            let build_ms = blas_build_ms + tlas_build_ms;

            Ok(Self {
                scene: top,
                build_ms,
                blas_build_ms,
                tlas_build_ms,
                blas_count: proto_scenes.len() as u32,
                instance_count: rt_scene.instances.len() as u32,
                triangle_count,
                has_instances: true,
            })
        } else {
            let t0 = Instant::now();
            let mut top = EmbreeScene::new(device)?;
            let (verts, idxs) = pack_gpu_triangles(&rt_scene.triangles);
            top.add_triangle_mesh(&verts, &idxs)?;
            top.commit()?;
            let build_ms = t0.elapsed().as_secs_f64() * 1e3;
            Ok(Self {
                scene: top,
                build_ms,
                blas_build_ms: build_ms,
                tlas_build_ms: 0.0,
                blas_count: 1,
                instance_count: 1,
                triangle_count,
                has_instances: false,
            })
        }
    }
}

impl CpuRtAccel for Embree4Accel {
    fn backend(&self) -> CpuRtBackend {
        CpuRtBackend::Embree4
    }

    fn backend_label(&self) -> &'static str {
        "Intel Embree 4.5.0 CPU"
    }

    fn build_ms(&self) -> f64 {
        self.build_ms
    }

    fn blas_build_ms(&self) -> f64 {
        self.blas_build_ms
    }

    fn tlas_build_ms(&self) -> f64 {
        self.tlas_build_ms
    }

    fn blas_count(&self) -> u32 {
        self.blas_count
    }

    fn instance_count(&self) -> u32 {
        self.instance_count
    }

    fn triangle_count(&self) -> usize {
        self.triangle_count
    }

    fn world_triangles(&self) -> Option<&[GpuRtTriangle]> {
        None
    }

    #[inline]
    fn intersect_closest(&self, origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> Option<CpuRtHit> {
        let hit = self.scene.intersect1(origin, dir, t_min, t_max)?;
        let inst_idx = if self.has_instances && hit.inst_id != RTC_INVALID_GEOMETRY_ID {
            hit.inst_id
        } else {
            INVALID_ID
        };
        Some(CpuRtHit {
            t: hit.t,
            u: hit.u,
            v: hit.v,
            tri_idx: hit.prim_id,
            inst_idx,
        })
    }

    #[inline]
    fn occluded(&self, origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> bool {
        self.scene.occluded1(origin, dir, t_min, t_max)
    }
}

/// Built-in Rust binned-SAH [`StudioBvh`] backend implementing [`CpuRtAccel`].
pub struct StudioBvhAccel {
    bvh: StudioBvh,
    world_tris: Vec<GpuRtTriangle>,
    compact_to_world: Vec<u32>,
    build_ms: f64,
    triangle_count: usize,
}

impl StudioBvhAccel {
    pub fn from_rt_scene(rt_scene: &RtScene) -> Result<Self, EmbreeError> {
        let world_tris = materialize_world_triangles_readonly(rt_scene)?;
        if world_tris.is_empty() {
            return Err(EmbreeError::InvalidInput(
                "scene contains zero triangles".into(),
            ));
        }

        let t0 = Instant::now();
        let mut compact = Vec::with_capacity(world_tris.len());
        let mut compact_to_world = Vec::with_capacity(world_tris.len());
        for (wi, tri) in world_tris.iter().enumerate() {
            let p0 = tri.p0;
            let p1 = [tri.p0[0] + tri.e1[0], tri.p0[1] + tri.e1[1], tri.p0[2] + tri.e1[2]];
            let p2 = [tri.p0[0] + tri.e2[0], tri.p0[1] + tri.e2[1], tri.p0[2] + tri.e2[2]];
            let Ok(mut ct) = CompactTriangle::from_vertices_flat(p0, p1, p2, tri.material_id, 0) else {
                continue;
            };
            ct.n = [tri.n0, tri.n1, tri.n2];
            ct.uv = [tri.uv0, tri.uv1, tri.uv2];
            compact.push(ct);
            compact_to_world.push(wi as u32);
        }
        let bvh = StudioBvh::build(compact, Vec::new(), 1e6).map_err(EmbreeError::BvhFallback)?;
        let build_ms = t0.elapsed().as_secs_f64() * 1e3;
        let triangle_count = world_tris.len();

        Ok(Self {
            bvh,
            world_tris,
            compact_to_world,
            build_ms,
            triangle_count,
        })
    }
}

impl StudioBvhAccel {
    /// How many bytes the tree and its own copy of the triangles take.
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.bvh.memory_bytes()
            + std::mem::size_of_val(&*self.world_tris)
            + std::mem::size_of_val(&*self.compact_to_world)
    }
}

impl CpuRtAccel for StudioBvhAccel {
    fn backend(&self) -> CpuRtBackend {
        CpuRtBackend::BuiltinBvh
    }

    fn backend_label(&self) -> &'static str {
        "StudioBvh CPU"
    }

    fn build_ms(&self) -> f64 {
        self.build_ms
    }

    fn blas_build_ms(&self) -> f64 {
        self.build_ms
    }

    fn tlas_build_ms(&self) -> f64 {
        0.0
    }

    fn blas_count(&self) -> u32 {
        1
    }

    fn instance_count(&self) -> u32 {
        1
    }

    fn triangle_count(&self) -> usize {
        self.triangle_count
    }

    fn world_triangles(&self) -> Option<&[GpuRtTriangle]> {
        Some(&self.world_tris)
    }

    #[inline]
    fn intersect_closest(&self, origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> Option<CpuRtHit> {
        if !valid_ray(origin, dir, t_min, t_max) {
            return None;
        }
        let ray = Ray {
            origin: Vec3::new(f64::from(origin[0]), f64::from(origin[1]), f64::from(origin[2])),
            dir: Vec3::new(f64::from(dir[0]), f64::from(dir[1]), f64::from(dir[2])),
            t_min: f64::from(t_min),
            t_max: f64::from(t_max),
        };
        let hit = self.bvh.intersect(&ray)?;
        let RichHitKind::Triangle { tri_idx } = hit.kind else {
            return None;
        };
        let world_idx = self.compact_to_world[tri_idx as usize];
        let wt = &self.world_tris[world_idx as usize];
        let (u, v) = barycentrics_for_hit(wt, hit.pos);
        Some(CpuRtHit {
            t: hit.t as f32,
            u,
            v,
            tri_idx: world_idx,
            inst_idx: INVALID_ID,
        })
    }

    #[inline]
    fn occluded(&self, origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> bool {
        if !valid_ray(origin, dir, t_min, t_max) {
            return false;
        }
        let ray = Ray {
            origin: Vec3::new(f64::from(origin[0]), f64::from(origin[1]), f64::from(origin[2])),
            dir: Vec3::new(f64::from(dir[0]), f64::from(dir[1]), f64::from(dir[2])),
            t_min: f64::from(t_min),
            t_max: f64::from(t_max),
        };
        self.bvh.any_hit_opaque(&ray)
    }
}

/// Builds a [`CpuRtAccel`] for `rt_scene` according to `requested`.
/// In [`CpuRtBackend::Auto`], tries Intel Embree 4 and falls back cleanly to [`StudioBvhAccel`].
pub fn build_cpu_rt_accel(
    rt_scene: &RtScene,
    requested: CpuRtBackend,
) -> Result<Box<dyn CpuRtAccel>, EmbreeError> {
    build_cpu_rt_accel_with_dir(rt_scene, requested, None)
}

/// Same as [`build_cpu_rt_accel`] with an explicit Embree directory override (for fallback testing).
pub fn build_cpu_rt_accel_with_dir(
    rt_scene: &RtScene,
    requested: CpuRtBackend,
    embree_dir_override: Option<&Path>,
) -> Result<Box<dyn CpuRtAccel>, EmbreeError> {
    match requested {
        CpuRtBackend::BuiltinBvh => Ok(Box::new(StudioBvhAccel::from_rt_scene(rt_scene)?)),
        CpuRtBackend::Embree4 => Ok(Box::new(Embree4Accel::from_rt_scene(
            rt_scene,
            embree_dir_override,
        )?)),
        CpuRtBackend::Auto => match Embree4Accel::from_rt_scene(rt_scene, embree_dir_override) {
            Ok(embree) => Ok(Box::new(embree)),
            Err(_) => Ok(Box::new(StudioBvhAccel::from_rt_scene(rt_scene)?)),
        },
    }
}

fn pack_gpu_triangles(tris: &[GpuRtTriangle]) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
    let mut verts = Vec::with_capacity(tris.len() * 3);
    let mut idxs = Vec::with_capacity(tris.len());
    for (ti, t) in tris.iter().enumerate() {
        let base = (ti * 3) as u32;
        let p0 = t.p0;
        let p1 = [t.p0[0] + t.e1[0], t.p0[1] + t.e1[1], t.p0[2] + t.e1[2]];
        let p2 = [t.p0[0] + t.e2[0], t.p0[1] + t.e2[1], t.p0[2] + t.e2[2]];
        verts.push(p0);
        verts.push(p1);
        verts.push(p2);
        idxs.push([base, base + 1, base + 2]);
    }
    (verts, idxs)
}

#[inline]
fn barycentrics_for_hit(tri: &GpuRtTriangle, pos: Vec3) -> (f32, f32) {
    let v0v1 = Vec3::new(f64::from(tri.e1[0]), f64::from(tri.e1[1]), f64::from(tri.e1[2]));
    let v0v2 = Vec3::new(f64::from(tri.e2[0]), f64::from(tri.e2[1]), f64::from(tri.e2[2]));
    let pvec = pos - Vec3::new(f64::from(tri.p0[0]), f64::from(tri.p0[1]), f64::from(tri.p0[2]));
    let d00 = v0v1.dot(v0v1);
    let d01 = v0v1.dot(v0v2);
    let d11 = v0v2.dot(v0v2);
    let d20 = pvec.dot(v0v1);
    let d21 = pvec.dot(v0v2);
    let denom = d00 * d11 - d01 * d01;
    if denom.abs() <= 1e-24 {
        return (0.0, 0.0);
    }
    let inv = 1.0 / denom;
    let u = ((d11 * d20 - d01 * d21) * inv).clamp(0.0, 1.0) as f32;
    let v = ((d00 * d21 - d01 * d20) * inv).clamp(0.0, 1.0) as f32;
    (u, v)
}

#[inline]
fn xform_point_3x4(m: &[f32; 12], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3],
        m[4] * p[0] + m[5] * p[1] + m[6] * p[2] + m[7],
        m[8] * p[0] + m[9] * p[1] + m[10] * p[2] + m[11],
    ]
}

#[inline]
fn xform_vec_3x4(m: &[f32; 12], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[1] * v[1] + m[2] * v[2],
        m[4] * v[0] + m[5] * v[1] + m[6] * v[2],
        m[8] * v[0] + m[9] * v[1] + m[10] * v[2],
    ]
}

#[inline]
fn xform_normal_inv_t(gpu_inst: &gpu::compute_rt::GpuRtInstance, n: [f32; 3]) -> [f32; 3] {
    let raw = [
        gpu_inst.inv_t_row0[0] * n[0]
            + gpu_inst.inv_t_row0[1] * n[1]
            + gpu_inst.inv_t_row0[2] * n[2],
        gpu_inst.inv_t_row1[0] * n[0]
            + gpu_inst.inv_t_row1[1] * n[1]
            + gpu_inst.inv_t_row1[2] * n[2],
        gpu_inst.inv_t_row2[0] * n[0]
            + gpu_inst.inv_t_row2[1] * n[1]
            + gpu_inst.inv_t_row2[2] * n[2],
    ];
    let len = (raw[0] * raw[0] + raw[1] * raw[1] + raw[2] * raw[2]).sqrt();
    if len > 1e-12 && len.is_finite() {
        [raw[0] / len, raw[1] / len, raw[2] / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

fn materialize_world_triangles_readonly(rt_scene: &RtScene) -> Result<Vec<GpuRtTriangle>, EmbreeError> {
    let total = rt_scene.checked_triangle_count()
        .map_err(|e| EmbreeError::InvalidInput(e.to_string()))? as usize;
    if rt_scene.triangles.len() == total {
        return Ok(rt_scene.triangles.clone());
    }
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| EmbreeError::InvalidInput("cannot allocate expanded triangle storage".into()))?;
    out.extend_from_slice(rt_scene.direct_triangles());
    for (instance, inst) in rt_scene.instances.iter().enumerate() {
        let proto = &rt_scene.prototypes[inst.prototype_id as usize];
        let start = proto.tri_offset as usize;
        let tris = &rt_scene.proto_triangles[start..start + proto.tri_count as usize];
        let gpu_inst = inst.to_gpu(proto.tri_offset);
        let det_sign = gpu_inst.inv_t_row0[3];
        for (primitive, tri) in tris.iter().enumerate() {
            let mut wt = *tri;
            wt.light_id = rt_scene.instance_light_id(instance as u32, primitive as u32);
            let p0 = xform_point_3x4(&inst.transform, tri.p0);
            let p1 = xform_point_3x4(
                &inst.transform,
                [tri.p0[0] + tri.e1[0], tri.p0[1] + tri.e1[1], tri.p0[2] + tri.e1[2]],
            );
            let p2 = xform_point_3x4(
                &inst.transform,
                [tri.p0[0] + tri.e2[0], tri.p0[1] + tri.e2[1], tri.p0[2] + tri.e2[2]],
            );
            wt.p0 = p0;
            if det_sign < 0.0 {
                wt.e1 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
                wt.e2 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                wt.n0 = xform_normal_inv_t(&gpu_inst, tri.n0);
                wt.n1 = xform_normal_inv_t(&gpu_inst, tri.n2);
                wt.n2 = xform_normal_inv_t(&gpu_inst, tri.n1);
                wt.t0 = xform_vec_3x4(&inst.transform, tri.t0);
                wt.t1 = xform_vec_3x4(&inst.transform, tri.t2);
                wt.t2 = xform_vec_3x4(&inst.transform, tri.t1);
                wt.uv1 = tri.uv2;
                wt.uv2 = tri.uv1;
            } else {
                wt.e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                wt.e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
                wt.n0 = xform_normal_inv_t(&gpu_inst, tri.n0);
                wt.n1 = xform_normal_inv_t(&gpu_inst, tri.n1);
                wt.n2 = xform_normal_inv_t(&gpu_inst, tri.n2);
                wt.t0 = xform_vec_3x4(&inst.transform, tri.t0);
                wt.t1 = xform_vec_3x4(&inst.transform, tri.t1);
                wt.t2 = xform_vec_3x4(&inst.transform, tri.t2);
            }
            if inst.material_id != INVALID_ID {
                wt.material_id = inst.material_id;
            }
            out.push(wt);
        }
    }
    Ok(out)
}

/// Resolves the hit triangle (with world-space edges/normals/tangents) and material ID from a [`CpuRtHit`].
#[inline]
pub fn resolve_hit_triangle(
    scene: &RtScene,
    accel: &dyn CpuRtAccel,
    hit: CpuRtHit,
) -> (GpuRtTriangle, f32) {
    if let Some(world) = accel.world_triangles() {
        let tri = world[hit.tri_idx as usize];
        return (tri, 1.0);
    }
    if hit.inst_idx == INVALID_ID {
        let tri = scene.direct_triangles()[hit.tri_idx as usize];
        return (tri, 1.0);
    }
    let inst: &RtInstance = &scene.instances[hit.inst_idx as usize];
    let proto = &scene.prototypes[inst.prototype_id as usize];
    let mut tri = scene.proto_triangles[proto.tri_offset as usize + (hit.prim_id_or_tri(hit.tri_idx) as usize)];
    tri.light_id = scene.instance_light_id(hit.inst_idx, hit.tri_idx);
    let gpu_inst = inst.to_gpu(proto.tri_offset);
    let det_sign = gpu_inst.inv_t_row0[3];
    tri.p0 = xform_point_3x4(&inst.transform, tri.p0);
    tri.e1 = xform_vec_3x4(&inst.transform, tri.e1);
    tri.e2 = xform_vec_3x4(&inst.transform, tri.e2);
    tri.n0 = xform_normal_inv_t(&gpu_inst, tri.n0);
    tri.n1 = xform_normal_inv_t(&gpu_inst, tri.n1);
    tri.n2 = xform_normal_inv_t(&gpu_inst, tri.n2);
    tri.t0 = xform_vec_3x4(&inst.transform, tri.t0);
    tri.t1 = xform_vec_3x4(&inst.transform, tri.t1);
    tri.t2 = xform_vec_3x4(&inst.transform, tri.t2);
    if inst.material_id != INVALID_ID {
        tri.material_id = inst.material_id;
    }
    (tri, det_sign)
}

trait HitTriIdxExt {
    fn prim_id_or_tri(self, v: u32) -> u32;
}
impl HitTriIdxExt for CpuRtHit {
    #[inline]
    fn prim_id_or_tri(self, v: u32) -> u32 {
        v
    }
}
