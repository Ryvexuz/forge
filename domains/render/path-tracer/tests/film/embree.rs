//! Intel's Embree 4 (Apache-2.0), to measure ours against. Nothing that we ship uses it: the folder with
//! its library is named by `FORGE_FILM_EMBREE`.

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use foundation::dynlib::{DynLib, DynLibError};
use gpu::compute_rt::{GpuRtTriangle, INVALID_ID, RtScene};
use path_tracer::accel::{CpuRtAccel, CpuRtHit, valid_ray};
use path_tracer::hair::CompactHairSegment;

pub const LABEL: &str = "Intel Embree";
type Result<T> = std::result::Result<T, String>;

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

const _: () = {
    assert!(core::mem::size_of::<RtcRay>() == 48);
    assert!(core::mem::size_of::<RtcHit>() == 48);
    assert!(core::mem::size_of::<RtcRayHit>() == 96);
};

type FnRtcNewDevice = unsafe extern "C" fn(*const c_char) -> RtcDevicePtr;
type FnRtcReleaseDevice = unsafe extern "C" fn(RtcDevicePtr);
type FnRtcGetDeviceError = unsafe extern "C" fn(RtcDevicePtr) -> u32;
type FnRtcGetDeviceLastErrorMessage = unsafe extern "C" fn(RtcDevicePtr) -> *const c_char;
type FnRtcSetDeviceErrorFunction = unsafe extern "C" fn(RtcDevicePtr, RtcErrorFn, *mut c_void);

type RtcMemoryMonitorFn = Option<unsafe extern "C" fn(*mut c_void, isize, bool) -> bool>;
type FnRtcSetDeviceMemoryMonitorFunction =
    unsafe extern "C" fn(RtcDevicePtr, RtcMemoryMonitorFn, *mut c_void);

type FnRtcNewScene = unsafe extern "C" fn(RtcDevicePtr) -> RtcScenePtr;
type FnRtcReleaseScene = unsafe extern "C" fn(RtcScenePtr);
type FnRtcCommitScene = unsafe extern "C" fn(RtcScenePtr);
type FnRtcSetSceneFlags = unsafe extern "C" fn(RtcScenePtr, u32);
type FnRtcSetSceneBuildQuality = unsafe extern "C" fn(RtcScenePtr, u32);

type FnRtcNewGeometry = unsafe extern "C" fn(RtcDevicePtr, u32) -> RtcGeometryPtr;
type FnRtcReleaseGeometry = unsafe extern "C" fn(RtcGeometryPtr);
type FnRtcCommitGeometry = unsafe extern "C" fn(RtcGeometryPtr);
type FnRtcAttachGeometry = unsafe extern "C" fn(RtcScenePtr, RtcGeometryPtr) -> u32;
type FnRtcAttachGeometryByID = unsafe extern "C" fn(RtcScenePtr, RtcGeometryPtr, u32);

type FnRtcSetNewGeometryBuffer =
    unsafe extern "C" fn(RtcGeometryPtr, u32, u32, u32, usize, usize) -> *mut c_void;
type FnRtcSetGeometryBuildQuality = unsafe extern "C" fn(RtcGeometryPtr, u32);
type FnRtcUpdateGeometryBuffer = unsafe extern "C" fn(RtcGeometryPtr, u32, u32);
type FnRtcSetGeometryInstancedScene = unsafe extern "C" fn(RtcGeometryPtr, RtcScenePtr);
type FnRtcSetGeometryTransform = unsafe extern "C" fn(RtcGeometryPtr, u32, u32, *const c_void);

type FnRtcIntersect1 = unsafe extern "C" fn(RtcScenePtr, *mut RtcRayHit, *const c_void);
type FnRtcOccluded1 = unsafe extern "C" fn(RtcScenePtr, *mut RtcRay, *const c_void);

/// Adds up what Embree takes and gives back, in the counter that `counter` points to.
unsafe extern "C" fn count_memory(counter: *mut c_void, bytes: isize, _after: bool) -> bool {
    // SAFETY: `EmbreeDevice` gives its own counter here and outlives the device in it.
    unsafe { &*counter.cast::<AtomicIsize>() }.fetch_add(bytes, Ordering::Relaxed);
    true
}

unsafe extern "C" fn silent_embree_error_cb(
    _user_ptr: *mut c_void,
    _code: u32,
    _msg: *const c_char,
) {
}

/// Dynamically loaded Intel Embree 4 C-ABI dispatch table.
pub struct EmbreeApi {
    _lib: DynLib,
    rtc_new_device: FnRtcNewDevice,
    rtc_release_device: FnRtcReleaseDevice,
    rtc_get_device_error: FnRtcGetDeviceError,
    rtc_get_device_last_error_message: FnRtcGetDeviceLastErrorMessage,
    rtc_set_device_error_function: FnRtcSetDeviceErrorFunction,
    rtc_set_device_memory_monitor_function: FnRtcSetDeviceMemoryMonitorFunction,
    rtc_new_scene: FnRtcNewScene,
    rtc_release_scene: FnRtcReleaseScene,
    rtc_commit_scene: FnRtcCommitScene,
    rtc_set_scene_flags: FnRtcSetSceneFlags,
    rtc_set_scene_build_quality: FnRtcSetSceneBuildQuality,
    rtc_new_geometry: FnRtcNewGeometry,
    rtc_release_geometry: FnRtcReleaseGeometry,
    rtc_commit_geometry: FnRtcCommitGeometry,
    rtc_attach_geometry: FnRtcAttachGeometry,
    rtc_attach_geometry_by_id: FnRtcAttachGeometryByID,
    rtc_set_new_geometry_buffer: FnRtcSetNewGeometryBuffer,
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

impl EmbreeApi {
    /// The library that `FORGE_FILM_EMBREE` names. It is never unloaded: the threads of a build with TBB
    /// may only just be starting. Nothing if the variable is not set.
    pub fn named() -> Option<Arc<Self>> {
        static API: OnceLock<Option<Arc<EmbreeApi>>> = OnceLock::new();
        API.get_or_init(|| {
            let folder = std::env::var_os("FORGE_FILM_EMBREE")?;
            Some(Self::load_from_dir(Path::new(&folder)).expect("Embree"))
        })
        .clone()
    }

    fn load_from_dir(dir: &Path) -> Result<Arc<Self>> {
        let (folder, name) = resolve_embree_lib_in_dir(dir)
            .ok_or_else(|| format!("no {EMBREE_LIB_CANDIDATES:?} in {}", dir.display()))?;
        let lib = DynLib::open_in_dir(&folder, name).map_err(|e| e.to_string())?;
        Self::with_symbols(lib).map_err(|e| e.to_string())
    }

    fn with_symbols(lib: DynLib) -> std::result::Result<Arc<Self>, DynLibError> {
        // SAFETY: Symbol names and C-ABI function pointer types match `embree4/rtcore*.h` v4.5.0.
        unsafe {
            Ok(Arc::new(Self {
                rtc_new_device: lib.symbol_str("rtcNewDevice")?,
                rtc_release_device: lib.symbol_str("rtcReleaseDevice")?,
                rtc_get_device_error: lib.symbol_str("rtcGetDeviceError")?,
                rtc_get_device_last_error_message: lib
                    .symbol_str("rtcGetDeviceLastErrorMessage")?,
                rtc_set_device_error_function: lib.symbol_str("rtcSetDeviceErrorFunction")?,
                rtc_set_device_memory_monitor_function: lib
                    .symbol_str("rtcSetDeviceMemoryMonitorFunction")?,
                rtc_new_scene: lib.symbol_str("rtcNewScene")?,
                rtc_release_scene: lib.symbol_str("rtcReleaseScene")?,
                rtc_commit_scene: lib.symbol_str("rtcCommitScene")?,
                rtc_set_scene_flags: lib.symbol_str("rtcSetSceneFlags")?,
                rtc_set_scene_build_quality: lib.symbol_str("rtcSetSceneBuildQuality")?,
                rtc_new_geometry: lib.symbol_str("rtcNewGeometry")?,
                rtc_release_geometry: lib.symbol_str("rtcReleaseGeometry")?,
                rtc_commit_geometry: lib.symbol_str("rtcCommitGeometry")?,
                rtc_attach_geometry: lib.symbol_str("rtcAttachGeometry")?,
                rtc_attach_geometry_by_id: lib.symbol_str("rtcAttachGeometryByID")?,
                rtc_set_new_geometry_buffer: lib.symbol_str("rtcSetNewGeometryBuffer")?,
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
    /// `config` as Embree documents it for `rtcNewDevice`, for example `threads=1`.
    pub fn with_config(api: Arc<EmbreeApi>, config: &CStr) -> Result<Arc<Self>> {
        // SAFETY: the text ends in a zero and is only read during the call; null is checked immediately.
        let raw = unsafe { (api.rtc_new_device)(config.as_ptr()) };
        if raw.is_null() {
            // SAFETY: `rtcGetDeviceLastErrorMessage(null)` returns static error string if creation failed.
            let msg_ptr = unsafe { (api.rtc_get_device_last_error_message)(core::ptr::null_mut()) };
            let msg = if msg_ptr.is_null() {
                // SAFETY: `rtcGetDeviceError(null)` reads thread-local error code.
                format!("error code {}", unsafe {
                    (api.rtc_get_device_error)(core::ptr::null_mut())
                })
            } else {
                // SAFETY: Embree returns a valid NUL-terminated error message.
                unsafe { CStr::from_ptr(msg_ptr) }
                    .to_string_lossy()
                    .into_owned()
            };
            return Err(format!("rtcNewDevice failed: {msg}"));
        }
        // SAFETY: `raw` is a valid non-null `RTCDevice`.
        unsafe {
            (api.rtc_set_device_error_function)(
                raw,
                Some(silent_embree_error_cb),
                core::ptr::null_mut(),
            );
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
    pub fn new(device: Arc<EmbreeDevice>) -> Result<Self> {
        // SAFETY: `device.raw` is a valid active `RTCDevice`.
        let raw = unsafe { (device.api.rtc_new_scene)(device.raw) };
        if raw.is_null() {
            return Err("Embree gave no scene".to_owned());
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
            bending: Vec::new(),
        })
    }

    /// Keeps the tree so that [`Self::refit`] can move what is in it. To be called before anything is added.
    pub fn set_bending(&mut self) {
        // SAFETY: `self.raw` is a valid scene without geometry.
        unsafe {
            (self.device.api.rtc_set_scene_flags)(
                self.raw,
                RTC_SCENE_FLAG_ROBUST | RTC_SCENE_FLAG_DYNAMIC,
            );
            (self.device.api.rtc_set_scene_build_quality)(self.raw, RTC_BUILD_QUALITY_MEDIUM);
        }
    }

    /// Adds triangles whose corners [`Self::refit`] may move later.
    pub fn add_bending_mesh(&mut self, vertices: &[[f32; 3]], indices: &[[u32; 3]]) -> Result<()> {
        self.add_triangles(vertices, indices, true).map(|_| ())
    }

    /// Moves the corners of the bending mesh `which`, in the order they were added, and fits the tree to them.
    pub fn refit(&mut self, which: usize, vertices: &[[f32; 3]]) -> Result<()> {
        let Some(mesh) = self
            .bending
            .get(which)
            .filter(|mesh| mesh.count == vertices.len())
        else {
            return Err("no bending mesh with so many vertices".into());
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
    pub fn add_hair(&mut self, segments: &[CompactHairSegment]) -> Result<u32> {
        if segments.is_empty() {
            return Err("no hair".into());
        }
        let api = &self.device.api;
        // SAFETY: the device is valid; every buffer is checked and filled as long as it was asked for.
        unsafe {
            let geom =
                (api.rtc_new_geometry)(self.device.raw, RTC_GEOMETRY_TYPE_ROUND_LINEAR_CURVE);
            if geom.is_null() {
                return Err("Embree gave no geometry".to_owned());
            }
            let buffer = |kind, format, size, count| {
                (api.rtc_set_new_geometry_buffer)(geom, kind, 0, format, size, count)
            };
            let points = buffer(
                RTC_BUFFER_TYPE_VERTEX,
                RTC_FORMAT_FLOAT4,
                16,
                segments.len() * 2,
            )
            .cast::<[f32; 4]>();
            let starts =
                buffer(RTC_BUFFER_TYPE_INDEX, RTC_FORMAT_UINT, 4, segments.len()).cast::<u32>();
            let flags =
                buffer(RTC_BUFFER_TYPE_FLAGS, RTC_FORMAT_UCHAR, 1, segments.len()).cast::<u8>();
            if points.is_null() || starts.is_null() || flags.is_null() {
                (api.rtc_release_geometry)(geom);
                return Err("Embree gave no buffer".to_owned());
            }
            for (i, s) in segments.iter().enumerate() {
                points.add(2 * i).write([s.p0[0], s.p0[1], s.p0[2], s.r0]);
                points
                    .add(2 * i + 1)
                    .write([s.p1[0], s.p1[1], s.p1[2], s.r1]);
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

    /// Validates vertices & indices and uploads a triangle mesh via `rtcSetNewGeometryBuffer`.
    pub fn add_triangle_mesh(
        &mut self,
        vertices: &[[f32; 3]],
        indices: &[[u32; 3]],
    ) -> Result<u32> {
        self.add_triangles(vertices, indices, false)
    }

    fn add_triangles(
        &mut self,
        vertices: &[[f32; 3]],
        indices: &[[u32; 3]],
        bending: bool,
    ) -> Result<u32> {
        validate_triangle_mesh(vertices, indices)?;
        let api = &self.device.api;
        // SAFETY: `self.device.raw` is valid.
        let geom = unsafe { (api.rtc_new_geometry)(self.device.raw, RTC_GEOMETRY_TYPE_TRIANGLE) };
        if geom.is_null() {
            return Err("Embree gave no geometry".to_owned());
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
            return Err("Embree gave no buffer".to_owned());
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

    /// Attaches an instanced prototype [`EmbreeScene`] using a row-major `3x4` affine transform.
    pub fn add_instance(
        &mut self,
        proto: &Arc<EmbreeScene>,
        transform_row_major_3x4: &[f32; 12],
        explicit_geom_id: Option<u32>,
    ) -> Result<u32> {
        if !proto.committed {
            return Err("instanced prototype EmbreeScene must be committed first".into());
        }
        if transform_row_major_3x4.iter().any(|v| !v.is_finite()) {
            return Err("instance transform contains NaN or Inf".into());
        }
        let api = &self.device.api;
        // SAFETY: `self.device.raw` and `proto.raw` are valid active handles.
        let geom = unsafe { (api.rtc_new_geometry)(self.device.raw, RTC_GEOMETRY_TYPE_INSTANCE) };
        if geom.is_null() {
            return Err("Embree gave no geometry".to_owned());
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

    pub fn commit(&mut self) -> Result<()> {
        // SAFETY: `self.raw` is a valid `RTCScene`.
        unsafe {
            (self.device.api.rtc_commit_scene)(self.raw);
        }
        self.committed = true;
        Ok(())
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

fn validate_triangle_mesh(vertices: &[[f32; 3]], indices: &[[u32; 3]]) -> Result<()> {
    if vertices.is_empty() || indices.is_empty() {
        return Err("triangle mesh must have non-empty vertices and indices".into());
    }
    for (vi, v) in vertices.iter().enumerate() {
        if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
            return Err(format!("non-finite vertex at index {vi}"));
        }
    }
    let v_count = vertices.len();
    for (ti, tri) in indices.iter().enumerate() {
        for &idx in tri {
            if (idx as usize) >= v_count {
                return Err(format!("triangle {ti} has no corner {idx} of {v_count}"));
            }
        }
    }
    Ok(())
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
    pub fn with_device(rt_scene: &RtScene, device: Arc<EmbreeDevice>) -> Result<Self> {
        let triangle_count = rt_scene
            .checked_triangle_count()
            .map_err(|e| e.to_string())? as usize;
        if triangle_count == 0 {
            return Err("scene contains zero triangles".into());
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
                    .ok_or("prototype triangle range out of bounds")?;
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
                    .ok_or("instance prototype_id out of bounds")?;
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
    fn backend_label(&self) -> &'static str {
        LABEL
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

    #[inline]
    fn intersect_closest(
        &self,
        origin: [f32; 3],
        dir: [f32; 3],
        t_min: f32,
        t_max: f32,
    ) -> Option<CpuRtHit> {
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
