//! GPU compute and render abstraction backed by `wgpu` (Vulkan & DX12),
//! paired with deterministic CPU references for cross-backend parity checks.

pub mod clean_net;
pub mod compute_rt;
pub mod flat;
pub mod nedo_compute;
mod offscreen;
mod pipelines;
pub mod presenter;
pub mod ray_query;
pub mod reference;
mod render_surface;
pub mod rt_types;
pub mod scene;
pub mod visbuffer;

pub use bytemuck;
pub use compute_rt::{COMPUTE_RT_WGSL, COMPUTE_TONEMAP_WGSL, GpuPathTracer, HW_RAY_QUERY_WGSL};
pub use nedo_compute::{
    GpuNedoKernel, NEDO_NET_F16_WGSL, NEDO_NET_F32_WGSL, NedoComputeTier, NedoGpuContext,
    NedoGpuStepOutput, dispatch_2d,
};
pub use offscreen::OffscreenPresenter;
pub use pipelines::{compute_pipeline, keep_pipelines_in, pipelines_made, render_pipeline};
pub use pollster;
pub use presenter::{NativeSurfaceTarget, SurfacePresenter};
pub use ray_query::{RAY_QUERY_BVH_WGSL, RAY_QUERY_HW_WGSL, RayQueryService};
pub use render_surface::RenderSurface;
pub use rt_types::{
    AccelBuildStats, GpuAddressMode, GpuTextureAtlas, GpuTextureDesc, GpuTextureFilter,
    GpuTextureFormat, RayTracingBackend,
};
pub use wgpu;

use std::fmt;
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, RwLock, Weak};

pub(crate) static WGPU_INIT_LOCK: Mutex<()> = Mutex::new(());
static GPU_CONTEXTS_CREATED: AtomicU64 = AtomicU64::new(0);
pub(crate) static WARP_EXEC_LOCK: Mutex<()> = Mutex::new(());
static SHARED_CONTEXT_CACHE: Mutex<Vec<Weak<GpuContext>>> = Mutex::new(Vec::new());
static VK_FILTER_INIT: Once = Once::new();

pub(crate) fn ensure_vulkan_naga_spv_filter() {
    VK_FILTER_INIT.call_once(|| {
        if std::env::var_os("VK_LAYER_MESSAGE_ID_FILTER").is_none() {
            // Naga 30's SPIR-V backend still writes ArrayStride decorations on workgroup arrays,
            // which Vulkan SDK 1.4.363+ spirv-val rejects as VUID-StandaloneSpirv-None-10684. Mute
            // only that ID so all real Vulkan validation checks remain active.
            // SAFETY: Executed once under `VK_FILTER_INIT` before any `wgpu::Instance` or Vulkan
            // device is created on another thread in this process.
            unsafe {
                std::env::set_var(
                    "VK_LAYER_MESSAGE_ID_FILTER",
                    "VUID-StandaloneSpirv-None-10684",
                );
            }
        }
    });
}

#[cfg(windows)]
fn read_windows_kits_root_from_registry() -> Vec<PathBuf> {
    use core::ffi::c_void;
    type Hkey = *mut c_void;
    const HKEY_LOCAL_MACHINE: Hkey = 0x8000_0002_usize as Hkey;
    const KEY_READ: u32 = 0x0002_0019;
    const KEY_WOW64_64KEY: u32 = 0x0100;
    const KEY_WOW64_32KEY: u32 = 0x0200;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            hkey: Hkey,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut Hkey,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: Hkey,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: Hkey) -> i32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey = to_wide("SOFTWARE\\Microsoft\\Windows Kits\\Installed Roots");
    let val_name = to_wide("KitsRoot10");
    let mut roots = Vec::new();

    for view_flag in [KEY_WOW64_64KEY, KEY_WOW64_32KEY, 0] {
        let mut hkey: Hkey = std::ptr::null_mut();
        // SAFETY: Valid static null-terminated UTF-16 subkey string and out pointer.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                subkey.as_ptr(),
                0,
                KEY_READ | view_flag,
                &mut hkey,
            )
        };
        if status != 0 || hkey.is_null() {
            continue;
        }
        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        // SAFETY: Query required buffer size for KitsRoot10 string.
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                std::ptr::null_mut(),
                &mut reg_type,
                std::ptr::null_mut(),
                &mut byte_len,
            )
        };
        if q1 == 0 && (reg_type == REG_SZ || reg_type == REG_EXPAND_SZ) && byte_len >= 2 {
            let mut buf = vec![0_u8; byte_len as usize];
            // SAFETY: `buf` has `byte_len` writable bytes.
            let q2 = unsafe {
                RegQueryValueExW(
                    hkey,
                    val_name.as_ptr(),
                    std::ptr::null_mut(),
                    &mut reg_type,
                    buf.as_mut_ptr(),
                    &mut byte_len,
                )
            };
            if q2 == 0 {
                let words: Vec<u16> = buf[..byte_len as usize]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .take_while(|&w| w != 0)
                    .collect();
                if !words.is_empty() {
                    let p = PathBuf::from(String::from_utf16_lossy(&words));
                    if !roots.contains(&p) {
                        roots.push(p);
                    }
                }
            }
        }
        // SAFETY: `hkey` was successfully opened by `RegOpenKeyExW`.
        unsafe {
            RegCloseKey(hkey);
        }
    }
    roots
}

#[cfg(windows)]
fn parse_dotted_version(name: &str) -> Option<Vec<u32>> {
    let mut parts = Vec::new();
    for seg in name.split('.') {
        let v = seg.parse::<u32>().ok()?;
        parts.push(v);
    }
    if parts.is_empty() { None } else { Some(parts) }
}

/// The compiler in `dir`. It loads `dxil.dll` itself, and needs it to sign shaders.
#[cfg(windows)]
fn dxc_with_dxil(dir: &Path) -> Option<String> {
    let dxc = dir.join("dxcompiler.dll");
    let dxil = dir.join("dxil.dll");
    if dxc.is_file() && dxil.is_file() {
        Some(dxc.to_string_lossy().into_owned())
    } else {
        None
    }
}

#[cfg(windows)]
fn find_dynamic_dxc_in_kits_root(root: &Path, arch: &str) -> Option<String> {
    let bin_dir = root.join("bin");
    if let Ok(entries) = std::fs::read_dir(&bin_dir) {
        let mut versioned: Vec<(Vec<u32>, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                if !path.is_dir() {
                    return None;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                let ver = parse_dotted_version(&name)?;
                Some((ver, path))
            })
            .collect();
        versioned.sort_by(|a, b| b.0.cmp(&a.0));
        for (_ver, ver_dir) in versioned {
            if let Some(dxc) = dxc_with_dxil(&ver_dir.join(arch)) {
                return Some(dxc);
            }
        }
    }
    if let Some(dxc) = dxc_with_dxil(&bin_dir.join(arch)) {
        return Some(dxc);
    }
    dxc_with_dxil(&root.join("Redist").join("D3D").join(arch))
}

#[cfg(windows)]
fn find_dynamic_dxc_path() -> Option<String> {
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86"
    };

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
        && let Some(dxc) = dxc_with_dxil(exe_dir)
    {
        return Some(dxc);
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if let Some(dxc) = dxc_with_dxil(&dir) {
                return Some(dxc);
            }
        }
    }

    if let Some(vulkan_sdk) = std::env::var_os("VULKAN_SDK") {
        let sdk = PathBuf::from(vulkan_sdk);
        for sub in ["Bin", "Bin32"] {
            if let Some(dxc) = dxc_with_dxil(&sdk.join(sub)) {
                return Some(dxc);
            }
        }
    }

    let mut kit_roots = read_windows_kits_root_from_registry();
    for env_key in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(pf) = std::env::var_os(env_key) {
            let candidate = PathBuf::from(pf).join("Windows Kits").join("10");
            if !kit_roots.contains(&candidate) {
                kit_roots.push(candidate);
            }
        }
    }
    for root in kit_roots {
        if let Some(dxc) = find_dynamic_dxc_in_kits_root(&root, arch) {
            return Some(dxc);
        }
    }

    for env_key in ["SystemRoot", "WINDIR"] {
        if let Some(sys_root) = std::env::var_os(env_key)
            && let Some(dxc) = dxc_with_dxil(&PathBuf::from(sys_root).join("System32"))
        {
            return Some(dxc);
        }
    }
    None
}

/// Discovers a portable DX12 shader compiler honoring an explicit `choice` string
/// (`fxc|staticdxc|dxc|dynamicdxc`), falling back cleanly to `Fxc` when unavailable.
#[must_use]
pub fn discover_dx12_compiler_from_choice(choice: Option<&str>) -> wgpu::Dx12Compiler {
    #[cfg(windows)]
    {
        let normalized = choice.map(|s| s.trim().to_ascii_lowercase());
        match normalized.as_deref() {
            Some("fxc") => wgpu::Dx12Compiler::Fxc,
            Some("staticdxc") => wgpu::Dx12Compiler::StaticDxc,
            Some("dxc" | "dynamicdxc") | None | Some("") => {
                if let Some(dxc_path) = find_dynamic_dxc_path() {
                    wgpu::Dx12Compiler::DynamicDxc { dxc_path }
                } else {
                    wgpu::Dx12Compiler::Fxc
                }
            }
            Some(_) => wgpu::Dx12Compiler::Fxc,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = choice;
        wgpu::Dx12Compiler::from_env().unwrap_or(wgpu::Dx12Compiler::Fxc)
    }
}

/// Discovers a portable DX12 shader compiler (`DynamicDxc` via `PATH`, `VULKAN_SDK`, or
/// Windows Kits registry/standard directories, honoring `WGPU_DX12_COMPILER`, with clean
/// fallback to `Fxc` when `dxcompiler.dll` + `dxil.dll` are unavailable).
#[must_use]
pub fn discover_dx12_compiler() -> wgpu::Dx12Compiler {
    let env_choice = std::env::var("WGPU_DX12_COMPILER").ok();
    discover_dx12_compiler_from_choice(env_choice.as_deref())
}

/// Whether a DX12 adapter has to use FXC because no compiler was asked for in
/// `WGPU_DX12_COMPILER`. Microsoft's software renderer spends over an hour on the first
/// dispatch of the path tracer as DXC compiles it, and seconds as FXC does.
#[must_use]
pub fn dx12_needs_fxc(
    backend: wgpu::Backend,
    device_type: wgpu::DeviceType,
    name: &str,
    choice: Option<&str>,
) -> bool {
    backend == wgpu::Backend::Dx12
        && is_software_adapter_info(device_type, name)
        && choice.is_none_or(|c| c.trim().is_empty())
}

pub(crate) fn wgpu_instance_descriptor(
    backends: wgpu::Backends,
    shader_compiler: wgpu::Dx12Compiler,
) -> wgpu::InstanceDescriptor {
    let mut flags = wgpu::InstanceFlags::from_env_or_default();
    // Under DX12 DynamicDxc, `InstanceFlags::DEBUG` injects `DXC_ARG_SKIP_OPTIMIZATIONS` (-Od),
    // which causes unoptimized DXIL alloca/control-flow blowup in `d3d10warp.dll`.
    if backends.contains(wgpu::Backends::DX12)
        && matches!(shader_compiler, wgpu::Dx12Compiler::DynamicDxc { .. })
        && std::env::var_os("WGPU_DEBUG").is_none()
    {
        flags.remove(wgpu::InstanceFlags::DEBUG);
    }
    // Under DX12 WARP + DynamicDxc, `D3D12SDKLayers.dll` (`VALIDATION`) raises an unhandled
    // `0x0000087D` exception inside `KERNELBASE.dll` on multi-dispatch compute pipelines.
    // Keep validation enabled on hardware adapters, Vulkan, and DX12 WARP FXC unless overridden.
    let warp_requested = std::env::var("WGPU_ADAPTER_NAME").ok().is_some_and(|s| {
        let lower = s.to_ascii_lowercase();
        lower.contains("basic render") || lower.contains("warp")
    });
    if backends.contains(wgpu::Backends::DX12)
        && warp_requested
        && std::env::var_os("WGPU_VALIDATION").is_none()
    {
        flags.remove(wgpu::InstanceFlags::VALIDATION);
    }

    wgpu::InstanceDescriptor {
        backends,
        flags,
        backend_options: wgpu::BackendOptions {
            gl: wgpu::GlBackendOptions::from_env_or_default(),
            dx12: wgpu::Dx12BackendOptions {
                shader_compiler,
                ..Default::default()
            },
            ..Default::default()
        },
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    }
}

use bytemuck::{Pod, Zeroable, cast_slice};
use wgpu::util::DeviceExt;

use crate::reference::{TriVertex, fnv1a64};

/// Supported `wgpu` hardware backends requested explicitly by parity tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendKind {
    Vulkan,
    Dx12,
    Gl,
}

impl BackendKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vulkan => "vulkan",
            Self::Dx12 => "dx12",
            Self::Gl => "gl",
        }
    }

    #[must_use]
    pub const fn to_wgpu(self) -> wgpu::Backends {
        match self {
            Self::Vulkan => wgpu::Backends::VULKAN,
            Self::Dx12 => wgpu::Backends::DX12,
            Self::Gl => wgpu::Backends::GL,
        }
    }
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BackendKind {
    type Err = GpuError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "vulkan" | "vk" => Ok(Self::Vulkan),
            "dx12" | "d3d12" => Ok(Self::Dx12),
            "gl" | "opengl" | "gles" => Ok(Self::Gl),
            other => Err(GpuError::UnknownBackend(other.to_owned())),
        }
    }
}

/// Summary of an enumerated hardware or software adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterSummary {
    pub backend: BackendKind,
    pub name: String,
    pub device_type: String,
    pub vendor: u32,
    pub device: u32,
    pub driver: String,
    pub is_software_fallback: bool,
}

impl AdapterSummary {
    /// Returns an explicit backend label that never disguises software emulation as hardware GPU.
    #[must_use]
    pub fn backend_label(&self) -> String {
        if self.is_software_fallback {
            format!("software-emulation:{}:{}", self.backend, self.name)
        } else {
            format!("gpu:{}:{}", self.backend, self.name)
        }
    }
}

/// wgpu cannot reconfigure a surface while another thread submits: the configure
/// fails, and it drops the buffer map callbacks it has collected, which leaves the
/// other thread's buffer mapped. Submits share this gate; a configure takes it alone.
static SURFACE_GATE: RwLock<()> = RwLock::new(());

/// [`wgpu::Queue::submit`] that a surface can be reconfigured next to. Every
/// submit on a device that may present goes through this.
pub fn submit<I: IntoIterator<Item = wgpu::CommandBuffer>>(
    queue: &wgpu::Queue,
    buffers: I,
) -> wgpu::SubmissionIndex {
    let _gate = SURFACE_GATE.read().unwrap_or_else(|e| e.into_inner());
    queue.submit(buffers)
}

/// The only way this crate configures a surface.
pub(crate) fn configure_surface(
    surface: &wgpu::Surface<'_>,
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
) {
    let _gate = SURFACE_GATE.write().unwrap_or_else(|e| e.into_inner());
    surface.configure(device, config);
}

/// Blocks until the GPU has finished everything submitted to `device`.
pub fn wait_idle(device: &wgpu::Device) {
    // Only a deadline or an unknown submission can make this fail.
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("waiting without a deadline");
}

/// Returns `true` when `(device_type, name)` identifies a CPU/software rasterizer
/// (such as DX12 WARP / Microsoft Basic Render Driver, llvmpipe, or SwiftShader).
#[must_use]
pub fn is_software_adapter_info(device_type: wgpu::DeviceType, name: &str) -> bool {
    if device_type == wgpu::DeviceType::Cpu {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.contains("microsoft basic render driver")
        || lower.contains("llvmpipe")
        || lower.contains("swiftshader")
}

/// Errors returned by backend discovery, device setup, or GPU execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuError {
    UnknownBackend(String),
    NoAdapter(BackendKind),
    HardwareAdapterRequired {
        found: AdapterSummary,
    },
    /// `WGPU_ADAPTER_NAME` names an adapter other than the one in use.
    OtherAdapter {
        wanted: String,
        in_use: String,
    },
    RequestDevice(String),
    BufferMap(String),
    InvalidInput(String),
    /// The device refused a command or a resource.
    Rejected(String),
    DeviceLost(String),
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBackend(s) => {
                write!(f, "unknown backend: '{s}' (expected vulkan|dx12|gl)")
            }
            Self::NoAdapter(b) => write!(f, "no wgpu adapter available for backend {b}"),
            Self::HardwareAdapterRequired { found } => write!(
                f,
                "hardware GPU adapter required, but only software fallback '{}' ({}) is available",
                found.name, found.backend
            ),
            Self::OtherAdapter { wanted, in_use } => write!(
                f,
                "WGPU_ADAPTER_NAME asks for '{wanted}', but the adapter in use is '{in_use}'"
            ),
            Self::RequestDevice(msg) => write!(f, "request_device failed: {msg}"),
            Self::BufferMap(msg) => write!(f, "buffer map failed: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid GPU input: {msg}"),
            Self::Rejected(msg) => write!(f, "GPU rejected the work: {msg}"),
            Self::DeviceLost(msg) => write!(f, "GPU device lost: {msg}"),
        }
    }
}

impl std::error::Error for GpuError {}

/// Embedded WGSL shader sources compiled via `wgpu`/`naga`.
pub const PREFIX_SUM_WGSL: &str = include_str!("../shaders/prefix_sum.wgsl");
pub const MATMUL_WGSL: &str = include_str!("../shaders/matmul.wgsl");
pub const TRIANGLES_WGSL: &str = include_str!("../shaders/triangles.wgsl");
/// Visibility buffer rasterization and shading. Also compiled by `adaptive-render`, so that both
/// renderers draw the same pixels.
pub const VISBUFFER_SHARED_WGSL: &str = include_str!("../shaders/visbuffer_shared.wgsl");
/// The complete visibility buffer shader of [`visbuffer`].
pub const VISBUFFER_WGSL: &str = concat!(
    include_str!("../shaders/visbuffer.wgsl"),
    include_str!("../shaders/visbuffer_shared.wgsl"),
);
pub const CULL_HIZ_WGSL: &str = include_str!("../shaders/cull_hiz.wgsl");
pub const DAG_CUT_WGSL: &str = include_str!("../shaders/dag_cut.wgsl");
pub const DAG_COMPACT_WGSL: &str = include_str!("../shaders/dag_compact.wgsl");
pub const SURFACE_BLIT_WGSL: &str = include_str!("../shaders/surface_blit.wgsl");

/// Returns deterministic 64-bit FNV-1a hashes of the core 4 embedded WGSL shader sources.
#[must_use]
pub fn shader_hashes() -> [(&'static str, u64); 4] {
    [
        ("prefix_sum.wgsl", fnv1a64(PREFIX_SUM_WGSL.as_bytes())),
        ("matmul.wgsl", fnv1a64(MATMUL_WGSL.as_bytes())),
        ("triangles.wgsl", fnv1a64(TRIANGLES_WGSL.as_bytes())),
        ("visbuffer.wgsl", fnv1a64(VISBUFFER_WGSL.as_bytes())),
    ]
}

/// Returns the deterministic 64-bit FNV-1a hash of `compute_rt.wgsl`.
#[must_use]
pub fn compute_rt_shader_hash() -> u64 {
    fnv1a64(COMPUTE_RT_WGSL.as_bytes())
}

/// Returns deterministic 64-bit FNV-1a hashes of all 7 embedded WGSL shader sources.
#[must_use]
pub fn all_shader_hashes() -> [(&'static str, u64); 7] {
    [
        ("prefix_sum.wgsl", fnv1a64(PREFIX_SUM_WGSL.as_bytes())),
        ("matmul.wgsl", fnv1a64(MATMUL_WGSL.as_bytes())),
        ("triangles.wgsl", fnv1a64(TRIANGLES_WGSL.as_bytes())),
        ("visbuffer.wgsl", fnv1a64(VISBUFFER_WGSL.as_bytes())),
        ("cull_hiz.wgsl", fnv1a64(CULL_HIZ_WGSL.as_bytes())),
        ("dag_cut.wgsl", fnv1a64(DAG_CUT_WGSL.as_bytes())),
        ("dag_compact.wgsl", fnv1a64(DAG_COMPACT_WGSL.as_bytes())),
    ]
}

pub(crate) fn backend_from_wgpu(b: wgpu::Backend) -> Option<BackendKind> {
    match b {
        wgpu::Backend::Vulkan => Some(BackendKind::Vulkan),
        wgpu::Backend::Dx12 => Some(BackendKind::Dx12),
        wgpu::Backend::Gl => Some(BackendKind::Gl),
        _ => None,
    }
}

pub(crate) fn default_desktop_backends() -> wgpu::Backends {
    #[cfg(windows)]
    {
        // Exclude Backends::GL from default Windows discovery because probing WGL/OpenGL
        // loads vendor OpenGL ICDs (e.g. atio6axx.dll) that can raise 0xC0000409 on process exit.
        wgpu::Backends::VULKAN | wgpu::Backends::DX12
    }
    #[cfg(target_os = "linux")]
    {
        wgpu::Backends::VULKAN
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::GL
    }
}

pub(crate) fn shared_wgpu_instance(backends: wgpu::Backends) -> wgpu::Instance {
    wgpu_instance_with(backends, discover_dx12_compiler())
}

fn wgpu_instance_with(backends: wgpu::Backends, compiler: wgpu::Dx12Compiler) -> wgpu::Instance {
    ensure_vulkan_naga_spv_filter();
    wgpu::Instance::new(wgpu_instance_descriptor(backends, compiler))
}

/// Options governing [`GpuContext`] creation and shared-context compatibility matching.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GpuContextOptions {
    pub preferred_backend: Option<BackendKind>,
    pub required_features: wgpu::Features,
    pub require_hardware: bool,
}

/// Canonical single `wgpu` instance, adapter, device, and queue shared across Forge subsystems.
pub struct GpuContext {
    pub backend: BackendKind,
    pub adapter_info: AdapterSummary,
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub features: wgpu::Features,
    pub limits: wgpu::Limits,
    /// Why the device was lost, from the one callback a device has.
    lost: Arc<Mutex<Option<String>>>,
}

impl GpuContext {
    /// Bytes on the graphics card that everything made with this device takes together, if its
    /// driver leaves the counting to us. The memory it holds back for more is not in there.
    #[must_use]
    pub fn memory(&self) -> Option<u64> {
        let report = self.device.generate_allocator_report()?;
        Some(report.total_allocated_bytes)
    }
}

impl Drop for GpuContext {
    fn drop(&mut self) {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::wait_idle(&self.device);
        pipelines::end(&self.device);
    }
}

fn summarize_adapter(fallback_backend: BackendKind, info: &wgpu::AdapterInfo) -> AdapterSummary {
    let backend = backend_from_wgpu(info.backend).unwrap_or(fallback_backend);
    let is_software_fallback = is_software_adapter_info(info.device_type, &info.name);
    AdapterSummary {
        backend,
        name: info.name.clone(),
        device_type: format!("{:?}", info.device_type),
        vendor: info.vendor,
        device: info.device,
        driver: info.driver.clone(),
        is_software_fallback,
    }
}

fn gpu_preference(value: Option<&str>) -> wgpu::PowerPreference {
    if value.is_some_and(|v| v.trim().eq_ignore_ascii_case("integrated")) {
        wgpu::PowerPreference::LowPower
    } else {
        wgpu::PowerPreference::HighPerformance
    }
}

fn preferred_adapter(
    infos: &[wgpu::AdapterInfo],
    name: Option<&str>,
    preference: wgpu::PowerPreference,
    prefer_vulkan: bool,
    require_hardware: bool,
    fallback_backend: BackendKind,
) -> Result<usize, GpuError> {
    use wgpu::DeviceType;
    let named = name.and_then(|needle| {
        infos
            .iter()
            .position(|info| info.name.to_ascii_lowercase().contains(needle))
    });
    let index = named
        .or_else(|| {
            infos
                .iter()
                .enumerate()
                .filter(|(_, info)| !is_software_adapter_info(info.device_type, &info.name))
                .max_by_key(|(_, info)| {
                    let integrated = preference == wgpu::PowerPreference::LowPower;
                    let rank = match info.device_type {
                        DeviceType::DiscreteGpu if !integrated => 4,
                        DeviceType::IntegratedGpu if integrated => 4,
                        DeviceType::DiscreteGpu | DeviceType::IntegratedGpu => 3,
                        DeviceType::VirtualGpu => 2,
                        DeviceType::Other => 1,
                        DeviceType::Cpu => 0,
                    };
                    (prefer_vulkan && info.backend == wgpu::Backend::Vulkan, rank)
                })
                .map(|(index, _)| index)
        })
        .unwrap_or(0);
    let info = infos
        .get(index)
        .ok_or(GpuError::NoAdapter(fallback_backend))?;
    if require_hardware && is_software_adapter_info(info.device_type, &info.name) {
        return Err(GpuError::HardwareAdapterRequired {
            found: summarize_adapter(fallback_backend, info),
        });
    }
    Ok(index)
}

fn adapters_of(instance: &wgpu::Instance, backends: wgpu::Backends) -> Vec<wgpu::Adapter> {
    pollster::block_on(instance.enumerate_adapters(backends))
}

fn select_adapter(
    instance: &wgpu::Instance,
    backends: wgpu::Backends,
    explicit_backend_selection: bool,
    surface: Option<&wgpu::Surface<'_>>,
    fallback_backend: BackendKind,
    require_hardware: bool,
    force_software_fallback: bool,
) -> Result<wgpu::Adapter, GpuError> {
    if force_software_fallback {
        let mut sw_candidates: Vec<wgpu::Adapter> = adapters_of(instance, backends)
            .into_iter()
            .filter(|a| {
                let info = a.get_info();
                is_software_adapter_info(info.device_type, &info.name)
                    && surface.is_none_or(|s| a.is_surface_supported(s))
            })
            .collect();
        if let Some(a) = sw_candidates.pop().or_else(|| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: surface,
                force_fallback_adapter: true,
                ..Default::default()
            }))
            .ok()
        }) {
            return Ok(a);
        }
        return Err(GpuError::NoAdapter(fallback_backend));
    }
    let env_adapter_name = std::env::var("WGPU_ADAPTER_NAME")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let mut adapters: Vec<wgpu::Adapter> = adapters_of(instance, backends)
        .into_iter()
        .filter(|a| surface.is_none_or(|s| a.is_surface_supported(s)))
        .collect();

    let preference = if cfg!(target_os = "linux") {
        gpu_preference(std::env::var("FORGE_GPU_PREFERENCE").ok().as_deref())
    } else {
        wgpu::PowerPreference::HighPerformance
    };
    let request = |force_fallback_adapter| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: preference,
            compatible_surface: surface,
            force_fallback_adapter,
            ..Default::default()
        }))
        .ok()
    };
    let mut infos: Vec<_> = adapters.iter().map(wgpu::Adapter::get_info).collect();
    let matches_name = |info: &wgpu::AdapterInfo| {
        env_adapter_name
            .as_ref()
            .is_some_and(|name| info.name.to_ascii_lowercase().contains(name))
    };
    // Some backends only expose their software device via request_adapter.
    if env_adapter_name.is_some()
        && !infos.iter().any(matches_name)
        && let Some(fallback) = request(true)
        && matches_name(&fallback.get_info())
    {
        infos.push(fallback.get_info());
        adapters.push(fallback);
    }
    // Keep the backend's default device ahead of enumerated software fallbacks.
    if infos
        .iter()
        .all(|i| is_software_adapter_info(i.device_type, &i.name) && !matches_name(i))
    {
        let adapter = match request(false) {
            None if adapters.is_empty() => request(true),
            other => other,
        };
        if let Some(adapter) = adapter {
            infos.insert(0, adapter.get_info());
            adapters.insert(0, adapter);
        }
    }
    let index = preferred_adapter(
        &infos,
        env_adapter_name.as_deref(),
        preference,
        !explicit_backend_selection,
        require_hardware,
        fallback_backend,
    )?;
    Ok(adapters.swap_remove(index))
}

impl GpuContext {
    /// Creates a context honoring `options`, `WGPU_BACKEND` and `WGPU_ADAPTER_NAME`.
    /// On Linux, `FORGE_GPU_PREFERENCE=integrated` reverses the discrete-first
    /// hardware preference. A matching adapter name takes priority.
    pub fn new(options: GpuContextOptions) -> Result<Self, GpuError> {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Self::init_locked(options, None, false).map(|(ctx, _)| ctx)
    }

    /// Creates a dedicated software-fallback `GpuContext` (e.g. DX12 WARP) for diagnostic/crossover benchmarks.
    pub fn new_software_fallback(preferred_backend: Option<BackendKind>) -> Result<Self, GpuError> {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Self::init_locked(
            GpuContextOptions {
                preferred_backend,
                required_features: wgpu::Features::empty(),
                require_hardware: false,
            },
            None,
            true,
        )
        .map(|(ctx, _)| ctx)
    }

    /// Creates a `GpuContext` compatible with a newly created `Surface<'static>` from raw window handles.
    ///
    /// # Safety
    /// `raw_display_handle` and `raw_window_handle` must remain valid for the lifetime of the returned surface.
    pub(crate) unsafe fn new_with_surface(
        options: GpuContextOptions,
        raw_display_handle: wgpu::rwh::RawDisplayHandle,
        raw_window_handle: wgpu::rwh::RawWindowHandle,
    ) -> Result<(Self, wgpu::Surface<'static>), GpuError> {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (ctx, surf) = Self::init_locked(
            options,
            Some((raw_display_handle, raw_window_handle)),
            false,
        )?;
        Ok((ctx, surf.expect("surface requested")))
    }

    fn init_locked(
        options: GpuContextOptions,
        window: Option<(wgpu::rwh::RawDisplayHandle, wgpu::rwh::RawWindowHandle)>,
        force_software_fallback: bool,
    ) -> Result<(Self, Option<wgpu::Surface<'static>>), GpuError> {
        let env_backends = wgpu::Backends::from_env();
        let (backends, explicit_backend_selection, fallback_backend) =
            if let Some(pref) = options.preferred_backend {
                (pref.to_wgpu(), true, pref)
            } else if let Some(env_b) = env_backends {
                let fb = if env_b == wgpu::Backends::DX12 {
                    BackendKind::Dx12
                } else if env_b == wgpu::Backends::GL {
                    BackendKind::Gl
                } else {
                    BackendKind::Vulkan
                };
                (env_b, true, fb)
            } else {
                (default_desktop_backends(), false, BackendKind::Vulkan)
            };

        let open = |compiler: wgpu::Dx12Compiler| {
            let instance = wgpu_instance_with(backends, compiler);
            let surface = match window {
                Some((raw_display_handle, raw_window_handle)) => {
                    let target = wgpu::SurfaceTargetUnsafe::RawHandle {
                        raw_display_handle: Some(raw_display_handle),
                        raw_window_handle,
                    };
                    // SAFETY: the caller keeps both handles valid for as long as the surface.
                    let surf = unsafe { instance.create_surface_unsafe(target) }.map_err(|e| {
                        GpuError::RequestDevice(format!("create_surface failed: {e}"))
                    })?;
                    Some(surf)
                }
                None => None,
            };
            let adapter = select_adapter(
                &instance,
                backends,
                explicit_backend_selection,
                surface.as_ref(),
                fallback_backend,
                options.require_hardware,
                force_software_fallback,
            )?;
            Ok::<_, GpuError>((instance, surface, adapter))
        };

        let mut opened = open(discover_dx12_compiler())?;
        let info = opened.2.get_info();
        let choice = std::env::var("WGPU_DX12_COMPILER").ok();
        if dx12_needs_fxc(info.backend, info.device_type, &info.name, choice.as_deref()) {
            // The compiler belongs to the instance, so open everything again.
            drop(opened);
            opened = open(wgpu::Dx12Compiler::Fxc)?;
        }
        let (instance, surface, adapter) = opened;

        let raw_info = adapter.get_info();
        let adapter_info = summarize_adapter(fallback_backend, &raw_info);
        let avail = adapter.features();
        if !avail.contains(options.required_features) {
            return Err(GpuError::RequestDevice(format!(
                "adapter '{}' ({}) lacks required features {:?}",
                adapter_info.name, adapter_info.backend, options.required_features
            )));
        }

        let mut features = options.required_features;
        if !adapter_info.is_software_fallback {
            if avail.contains(wgpu::Features::SUBGROUP) {
                features |= wgpu::Features::SUBGROUP;
            }
            if avail.contains(wgpu::Features::SHADER_F16) {
                features |= wgpu::Features::SHADER_F16;
            }
            if avail.contains(wgpu::Features::TIMESTAMP_QUERY) {
                features |= wgpu::Features::TIMESTAMP_QUERY;
            }
            if avail.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE) {
                features |= wgpu::Features::RG11B10UFLOAT_RENDERABLE;
            }
            if avail.contains(wgpu::Features::TEXTURE_COMPRESSION_BC) {
                features |= wgpu::Features::TEXTURE_COMPRESSION_BC;
            }
            if avail.contains(wgpu::Features::PIPELINE_CACHE) {
                features |= wgpu::Features::PIPELINE_CACHE;
            }
            let hw_rt = ray_query::HW_RT_FEATURES;
            if avail.contains(hw_rt) {
                features |= hw_rt;
            }
        } else if avail.contains(wgpu::Features::TIMESTAMP_QUERY) {
            features |= wgpu::Features::TIMESTAMP_QUERY;
        }
        if avail.contains(wgpu::Features::POLYGON_MODE_LINE) {
            features |= wgpu::Features::POLYGON_MODE_LINE;
        }

        let experimental_features = if features.intersects(ray_query::HW_RT_FEATURES) {
            // SAFETY: only hardware ray queries need this. Their shaders and acceleration
            // structures are ours and are tested under Vulkan validation.
            unsafe { wgpu::ExperimentalFeatures::enabled() }
        } else {
            wgpu::ExperimentalFeatures::disabled()
        };
        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("broadsword-forge-gpu-context"),
            required_features: features,
            required_limits: limits.clone(),
            experimental_features,
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| GpuError::RequestDevice(e.to_string()))?;
        let lost = Arc::new(Mutex::new(None));
        let seen = lost.clone();
        device.set_device_lost_callback(move |reason, message| {
            let mut slot = seen.lock().unwrap_or_else(|e| e.into_inner());
            slot.get_or_insert(format!("{reason:?}: {message}"));
        });

        GPU_CONTEXTS_CREATED.fetch_add(1, Ordering::Relaxed);
        let ctx = Self {
            backend: adapter_info.backend,
            adapter_info,
            instance,
            adapter,
            device,
            queue,
            features,
            limits,
            lost,
        };
        pipelines::begin(&ctx);
        // Report the device actually opened, which can differ from the request.
        if std::env::var_os("FORGE_REPORT_ADAPTER").is_some() {
            eprintln!(
                "FORGE_ADAPTER\t{}\t{}\t{}",
                ctx.backend,
                ctx.adapter_info.is_software_fallback,
                ctx.adapter_info.name.replace(['\t', '\r', '\n'], " ")
            );
        }
        Ok((ctx, surface))
    }

    /// Why the device was lost, once it is. Nothing can be drawn on it any more, and everything
    /// that was on it is gone. The context keeps the device's lost callback for itself, so any
    /// number of renderers on one device can ask here.
    #[must_use]
    pub fn lost(&self) -> Option<String> {
        self.lost.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Gives the device up on purpose, for example when it runs but no longer draws properly.
    /// Everything that watches [`Self::lost`] then recovers as if the driver had failed.
    pub fn give_up(&self, reason: &str) {
        self.lost
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert(reason.into());
        self.device.destroy();
    }

    #[must_use]
    pub fn is_software_fallback(&self) -> bool {
        self.adapter_info.is_software_fallback
    }

    #[must_use]
    pub fn backend_label(&self) -> String {
        self.adapter_info.backend_label()
    }
}

/// Fails when `WGPU_ADAPTER_NAME` names an adapter and `in_use` is another one.
///
/// Opening a context falls back to the best adapter there is, so programs keep working on a machine
/// without the named one. A measurement must call this with the name of the adapter it runs on, or
/// its numbers can belong to a different GPU than the one asked for.
pub fn require_named_adapter(in_use: &str) -> Result<(), GpuError> {
    named_adapter_in_use(in_use, std::env::var("WGPU_ADAPTER_NAME").ok())
}

fn named_adapter_in_use(in_use: &str, wanted: Option<String>) -> Result<(), GpuError> {
    match wanted {
        Some(wanted) if !goes_by(in_use, &wanted) => Err(GpuError::OtherAdapter {
            wanted,
            in_use: in_use.to_owned(),
        }),
        _ => Ok(()),
    }
}

/// Whether an adapter called `name` is one that `WGPU_ADAPTER_NAME=wanted` asks for. A blank
/// request accepts any.
fn goes_by(name: &str, wanted: &str) -> bool {
    name.to_ascii_lowercase()
        .contains(&wanted.trim().to_ascii_lowercase())
}

fn context_matches_options(ctx: &GpuContext, options: &GpuContextOptions) -> bool {
    if let Some(pref) = options.preferred_backend {
        if ctx.backend != pref {
            return false;
        }
    } else {
        // An explicitly opened GL device cannot satisfy Linux default discovery.
        let backends = wgpu::Backends::from_env();
        #[cfg(target_os = "linux")]
        let backends = Some(backends.unwrap_or_else(default_desktop_backends));
        if backends.is_some_and(|b| !b.contains(ctx.backend.to_wgpu())) {
            return false;
        }
        if std::env::var("WGPU_ADAPTER_NAME")
            .is_ok_and(|wanted| !goes_by(&ctx.adapter_info.name, &wanted))
        {
            return false;
        }
    }
    if !ctx.features.contains(options.required_features) {
        return false;
    }
    if options.require_hardware && ctx.adapter_info.is_software_fallback {
        return false;
    }
    true
}

/// Returns the shared process-wide [`GpuContext`] with default options, creating it if needed.
///
/// Uses weak caching so all live Forge subsystems share a single `wgpu::Device` while allowing
/// clean deterministic teardown before process exit once all owners drop their `Arc<GpuContext>`.
pub fn shared_context() -> Result<Arc<GpuContext>, GpuError> {
    shared_context_with(GpuContextOptions::default())
}

/// Returns a shared [`GpuContext`] compatible with `options`, creating one if none is active.
///
/// The cache lock is held across lookup, creation and insertion, so concurrent first callers
/// build exactly one context. Building outside the lock let each racer open its own
/// `wgpu::Instance` and device and drop the losers' copies at once, so `vkDestroyDevice` ran
/// while the winner was already creating labeled objects. Vulkan-Loader 1.4.341 frees the loader
/// device under a different mutex than `vkSetDebugUtilsObjectNameEXT` uses to walk the device
/// list, so that overlap was a use-after-free (SIGSEGV in `loader_get_icd_and_device`; fixed
/// upstream by Vulkan-Loader commit 5ee27b30).
/// Lock order is cache, then `WGPU_INIT_LOCK` (taken by `GpuContext::new` and `Drop`).
pub fn shared_context_with(options: GpuContextOptions) -> Result<Arc<GpuContext>, GpuError> {
    let mut cache = SHARED_CONTEXT_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.retain(|w| w.strong_count() > 0);
    for weak in cache.iter() {
        if let Some(ctx) = weak.upgrade()
            && ctx.lost().is_none()
            && context_matches_options(&ctx, &options)
        {
            return Ok(ctx);
        }
    }

    let ctx = Arc::new(GpuContext::new(options)?);
    cache.push(Arc::downgrade(&ctx));
    Ok(ctx)
}

/// Number of [`GpuContext`] devices opened in this process (each one is a `wgpu` instance and
/// device). Lets callers check that shared-context reuse did not open throwaway devices.
#[must_use]
pub fn gpu_contexts_created() -> u64 {
    GPU_CONTEXTS_CREATED.load(Ordering::Relaxed)
}

/// Enumerates all available `wgpu` adapters across Vulkan and DX12 (plus GL if explicitly configured).
#[must_use]
pub fn list_backends() -> Vec<AdapterSummary> {
    let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let backends = wgpu::Backends::from_env().unwrap_or_else(default_desktop_backends);
    let instance = shared_wgpu_instance(backends);
    let mut out = Vec::new();
    for adapter in adapters_of(&instance, backends) {
        let info = adapter.get_info();
        if let Some(backend) = backend_from_wgpu(info.backend) {
            out.push(summarize_adapter(backend, &info));
        }
    }
    out
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct MatmulParams {
    dim: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

/// Active `wgpu` device and queue bound to one shared [`GpuContext`].
pub struct GpuDevice {
    ctx: Arc<GpuContext>,
}

impl GpuDevice {
    /// Opens or reuses the shared [`GpuContext`] for `backend`.
    pub fn new(backend: BackendKind) -> Result<Self, GpuError> {
        let ctx = shared_context_with(GpuContextOptions {
            preferred_backend: Some(backend),
            ..Default::default()
        })?;
        Ok(Self { ctx })
    }

    /// Wraps an existing shared [`GpuContext`].
    #[must_use]
    pub fn from_context(ctx: Arc<GpuContext>) -> Self {
        Self { ctx }
    }

    #[must_use]
    pub fn context(&self) -> &Arc<GpuContext> {
        &self.ctx
    }

    #[must_use]
    pub fn backend(&self) -> BackendKind {
        self.ctx.backend
    }

    #[must_use]
    pub fn adapter_info(&self) -> &AdapterSummary {
        &self.ctx.adapter_info
    }

    #[must_use]
    pub fn is_software_fallback(&self) -> bool {
        self.ctx.is_software_fallback()
    }

    #[must_use]
    pub fn backend_label(&self) -> String {
        self.ctx.backend_label()
    }

    /// Compiles all embedded WGSL shaders on this device to verify grammar, types, and bindings.
    pub fn validate_wgsl_sources(&self) -> Result<(), GpuError> {
        for (name, src) in [
            ("prefix_sum.wgsl", PREFIX_SUM_WGSL),
            ("matmul.wgsl", MATMUL_WGSL),
            ("triangles.wgsl", TRIANGLES_WGSL),
            ("visbuffer.wgsl", VISBUFFER_WGSL),
            ("cull_hiz.wgsl", CULL_HIZ_WGSL),
            ("dag_cut.wgsl", DAG_CUT_WGSL),
            ("dag_compact.wgsl", DAG_COMPACT_WGSL),
            ("compute_rt.wgsl", COMPUTE_RT_WGSL),
            ("ray_query_bvh.wgsl", RAY_QUERY_BVH_WGSL),
        ] {
            let scope = self
                .ctx
                .device
                .push_error_scope(wgpu::ErrorFilter::Validation);
            let _module = self
                .ctx
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some(name),
                    source: wgpu::ShaderSource::Wgsl(src.into()),
                });
            if let Some(err) = pollster::block_on(scope.pop()) {
                return Err(GpuError::InvalidInput(format!(
                    "WGSL validation failed for {name}: {err}"
                )));
            }
        }
        Ok(())
    }

    /// Uploads `bytes` to a GPU storage buffer, copies to a staging buffer, maps, and returns bytes.
    pub fn buffer_roundtrip(&self, bytes: &[u8]) -> Result<Vec<u8>, GpuError> {
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        let aligned_len = (bytes.len() as u64).div_ceil(4) * 4;
        let mut padded = bytes.to_vec();
        padded.resize(aligned_len as usize, 0);

        let src_buf = self
            .ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("roundtrip-src"),
                contents: &padded,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            });
        let readback = self.readback_buffer(aligned_len);
        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("roundtrip-enc"),
            });
        encoder.copy_buffer_to_buffer(&src_buf, 0, &readback, 0, aligned_len);
        crate::submit(&self.ctx.queue, Some(encoder.finish()));

        let mut out = self.map_readback(&readback, aligned_len as usize)?;
        out.truncate(bytes.len());
        Ok(out)
    }

    /// Executes the 256-wide local inclusive prefix scan + 16-bucket atomic histogram shader.
    pub fn run_compute_int(&self, input: &[u32]) -> Result<(Vec<u32>, [u32; 16]), GpuError> {
        if input.is_empty() || !input.len().is_multiple_of(256) {
            return Err(GpuError::InvalidInput(format!(
                "compute-int input length ({}) must be a positive multiple of 256",
                input.len()
            )));
        }
        let workgroups = (input.len() / 256) as u32;
        let out_bytes = std::mem::size_of_val(input) as u64;
        let hist_bytes = (16 * std::mem::size_of::<u32>()) as u64;

        let in_buf = self
            .ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("prefix-in"),
                contents: cast_slice(input),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let out_buf = self.ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("prefix-out"),
            size: out_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let hist_buf = self
            .ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("prefix-hist"),
                contents: &[0_u8; 64],
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            });
        let out_readback = self.readback_buffer(out_bytes);
        let hist_readback = self.readback_buffer(hist_bytes);

        let module = self
            .ctx
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("prefix_sum.wgsl"),
                source: wgpu::ShaderSource::Wgsl(PREFIX_SUM_WGSL.into()),
            });
        let pipeline = crate::compute_pipeline(&self.ctx.device, &wgpu::ComputePipelineDescriptor {
                label: Some("prefix-sum-pipeline"),
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
        let bind_group = self
            .ctx
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("prefix-sum-bg"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: in_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: out_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: hist_buf.as_entire_binding(),
                    },
                ],
            });

        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("prefix-sum-enc"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("prefix-sum-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(workgroups, 1, 1);
        }
        encoder.copy_buffer_to_buffer(&out_buf, 0, &out_readback, 0, out_bytes);
        encoder.copy_buffer_to_buffer(&hist_buf, 0, &hist_readback, 0, hist_bytes);
        crate::submit(&self.ctx.queue, Some(encoder.finish()));

        let out_raw = self.map_readback(&out_readback, out_bytes as usize)?;
        let hist_raw = self.map_readback(&hist_readback, hist_bytes as usize)?;
        let scanned: Vec<u32> = cast_slice(&out_raw).to_vec();
        let hist_slice: &[u32] = cast_slice(&hist_raw);
        let mut hist = [0_u32; 16];
        hist.copy_from_slice(hist_slice);
        Ok((scanned, hist))
    }

    /// Executes `dim x dim` dense f32 matrix multiplication on the GPU.
    pub fn run_compute_float(&self, a: &[f32], b: &[f32], dim: u32) -> Result<Vec<f32>, GpuError> {
        let expected = (dim as usize) * (dim as usize);
        if dim == 0 || a.len() != expected || b.len() != expected {
            return Err(GpuError::InvalidInput(format!(
                "matmul dimension mismatch: dim={dim}, a.len()={}, b.len()={}",
                a.len(),
                b.len()
            )));
        }
        let params = MatmulParams {
            dim,
            _pad0: 0,
            _pad1: 0,
            _pad2: 0,
        };
        let bytes = (expected * std::mem::size_of::<f32>()) as u64;

        let params_buf = self
            .ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("matmul-params"),
                contents: bytemuck::bytes_of(&params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let a_buf = self
            .ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("matmul-a"),
                contents: cast_slice(a),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let b_buf = self
            .ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("matmul-b"),
                contents: cast_slice(b),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let c_buf = self.ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("matmul-c"),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let c_readback = self.readback_buffer(bytes);

        let module = self
            .ctx
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("matmul.wgsl"),
                source: wgpu::ShaderSource::Wgsl(MATMUL_WGSL.into()),
            });
        let pipeline = crate::compute_pipeline(&self.ctx.device, &wgpu::ComputePipelineDescriptor {
                label: Some("matmul-pipeline"),
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
        let bind_group = self
            .ctx
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("matmul-bg"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: params_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: a_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: b_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: c_buf.as_entire_binding(),
                    },
                ],
            });

        let wg = dim.div_ceil(16);
        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("matmul-enc"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("matmul-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(wg, wg, 1);
        }
        encoder.copy_buffer_to_buffer(&c_buf, 0, &c_readback, 0, bytes);
        crate::submit(&self.ctx.queue, Some(encoder.finish()));

        let raw = self.map_readback(&c_readback, bytes as usize)?;
        Ok(cast_slice(&raw).to_vec())
    }

    /// Renders `verts` (triangle list) into an offscreen `size x size` `Rgba8Unorm` texture with
    /// `Depth32Float` depth testing, returning tight row-major RGBA8 bytes.
    pub fn run_render_triangles(
        &self,
        verts: &[TriVertex],
        size: u32,
    ) -> Result<Vec<u8>, GpuError> {
        if size == 0 || !verts.len().is_multiple_of(3) {
            return Err(GpuError::InvalidInput(format!(
                "render requires size > 0 and triangle-list vertex count multiple of 3 (size={size}, verts={})",
                verts.len()
            )));
        }
        let extent = wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        };

        let color_tex = self.ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("render-color"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let depth_tex = self.ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("render-depth"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let vbuf = self
            .ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("render-vbuf"),
                contents: cast_slice(verts),
                usage: wgpu::BufferUsages::VERTEX,
            });

        let module = self
            .ctx
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("triangles.wgsl"),
                source: wgpu::ShaderSource::Wgsl(TRIANGLES_WGSL.into()),
            });
        let pipeline = crate::render_pipeline(&self.ctx.device, &wgpu::RenderPipelineDescriptor {
                label: Some("triangles-pipeline"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<TriVertex>() as wgpu::BufferAddress,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &[
                            wgpu::VertexAttribute {
                                offset: 0,
                                shader_location: 0,
                                format: wgpu::VertexFormat::Float32x3,
                            },
                            wgpu::VertexAttribute {
                                offset: 12,
                                shader_location: 1,
                                format: wgpu::VertexFormat::Float32x4,
                            },
                        ],
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    unclipped_depth: false,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            });

        let unpadded_bpr = size * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align) * align;
        let readback_bytes = (padded_bpr as u64) * (size as u64);
        let readback = self.readback_buffer(readback_bytes);

        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("render-enc"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("render-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 16.0 / 255.0,
                            g: 20.0 / 255.0,
                            b: 28.0 / 255.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_vertex_buffer(0, vbuf.slice(..));
            pass.draw(0..(verts.len() as u32), 0..1);
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(size),
                },
            },
            extent,
        );
        crate::submit(&self.ctx.queue, Some(encoder.finish()));

        let padded = self.map_readback(&readback, readback_bytes as usize)?;
        if padded_bpr == unpadded_bpr {
            return Ok(padded);
        }
        let mut tight = Vec::with_capacity((unpadded_bpr * size) as usize);
        for row in 0..(size as usize) {
            let start = row * (padded_bpr as usize);
            tight.extend_from_slice(&padded[start..start + (unpadded_bpr as usize)]);
        }
        Ok(tight)
    }

    fn readback_buffer(&self, size: u64) -> wgpu::Buffer {
        self.ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu-readback"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn map_readback(&self, buf: &wgpu::Buffer, len: usize) -> Result<Vec<u8>, GpuError> {
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        crate::wait_idle(&self.ctx.device);
        let map_res = rx
            .recv()
            .map_err(|e| GpuError::BufferMap(format!("channel recv failed: {e}")))?;
        map_res.map_err(|e| GpuError::BufferMap(e.to_string()))?;
        let data = slice.get_mapped_range().expect("the buffer is mapped");
        let out = data[..len].to_vec();
        drop(data);
        buf.unmap();
        Ok(out)
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::*;
    use wgpu::DeviceType::*;

    fn info(device_type: wgpu::DeviceType, name: &str) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: name.into(),
            ..wgpu::AdapterInfo::new(device_type, wgpu::Backend::Vulkan)
        }
    }

    #[test]
    fn hardware_preference_and_name_override() {
        let infos = [
            info(IntegratedGpu, "Radeon"),
            info(DiscreteGpu, "NVIDIA"),
            info(DiscreteGpu, "llvmpipe"),
        ];
        let choose = |preference, name| {
            preferred_adapter(
                &infos,
                name,
                gpu_preference(preference),
                true,
                false,
                BackendKind::Vulkan,
            )
        };
        assert_eq!(choose(None, None), Ok(1));
        assert_eq!(choose(Some("discrete"), None), Ok(1));
        assert_eq!(choose(Some("integrated"), None), Ok(0));
        assert_eq!(choose(Some("integrated"), Some("nvidia")), Ok(1));
        assert_eq!(choose(Some("discrete"), Some("radeon")), Ok(0));
        assert_eq!(choose(None, Some("llvmpipe")), Ok(2));
    }

    #[test]
    fn a_measurement_on_another_adapter_than_the_named_one_is_an_error() {
        let on = "AMD Radeon 740M Graphics (RADV PHOENIX2)";
        let check = |wanted: Option<&str>| named_adapter_in_use(on, wanted.map(str::to_owned));
        assert_eq!(check(None), Ok(()));
        assert_eq!(check(Some(" ")), Ok(()));
        assert_eq!(check(Some("radeon 740m ")), Ok(()));
        let refused = check(Some("NVIDIA")).unwrap_err();
        assert_eq!(
            refused,
            GpuError::OtherAdapter {
                wanted: "NVIDIA".to_owned(),
                in_use: on.to_owned(),
            }
        );
        let text = refused.to_string();
        assert!(text.contains("NVIDIA") && text.contains(on), "{text}");
    }

    #[test]
    fn software_only_is_explicit() {
        let infos = [info(Cpu, "llvmpipe")];
        let choose = |required| {
            preferred_adapter(
                &infos,
                None,
                gpu_preference(None),
                true,
                required,
                BackendKind::Vulkan,
            )
        };
        assert_eq!(choose(false), Ok(0));
        assert!(matches!(
            choose(true),
            Err(GpuError::HardwareAdapterRequired { found }) if found.is_software_fallback
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_default_is_vulkan_only() {
        assert_eq!(default_desktop_backends(), wgpu::Backends::VULKAN);
    }
}
