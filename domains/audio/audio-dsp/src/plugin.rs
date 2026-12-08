//! Hand-declared CLAP C-ABI types and `#[cfg(windows)]` dynamic plugin host.

use crate::block::Block;
use crate::processor::DspError;
use core::ffi::{c_char, c_void};
use std::path::{Path, PathBuf};

/// CLAP semantic version struct (`clap_version_t`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClapVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

/// Current CLAP ABI target version (`1.2.2`).
pub const CLAP_VERSION_INIT: ClapVersion = ClapVersion {
    major: 1,
    minor: 2,
    patch: 2,
};

pub const CLAP_PROCESS_ERROR: i32 = 0;
pub const CLAP_PROCESS_CONTINUE: i32 = 1;
pub const CLAP_AUDIO_PORT_IS_MAIN: u32 = 1 << 0;
pub const CLAP_INVALID_ID: u32 = u32::MAX;

pub const CLAP_PLUGIN_FACTORY_ID: &[u8] = b"clap.plugin-factory\0";
pub const CLAP_EXT_AUDIO_PORTS: &[u8] = b"clap.audio-ports\0";
pub const CLAP_PORT_STEREO: &[u8] = b"stereo\0";

#[repr(C)]
pub struct ClapPluginEntry {
    pub clap_version: ClapVersion,
    pub init: Option<unsafe extern "C" fn(plugin_path: *const c_char) -> bool>,
    pub deinit: Option<unsafe extern "C" fn()>,
    pub get_factory: Option<unsafe extern "C" fn(factory_id: *const c_char) -> *const c_void>,
}

// SAFETY: `ClapPluginEntry` only holds immutable metadata and C function pointers; `test_gain`
// exports it as a `pub static` symbol.
unsafe impl Sync for ClapPluginEntry {}

#[repr(C)]
pub struct ClapPluginDescriptor {
    pub clap_version: ClapVersion,
    pub id: *const c_char,
    pub name: *const c_char,
    pub vendor: *const c_char,
    pub url: *const c_char,
    pub manual_url: *const c_char,
    pub support_url: *const c_char,
    pub version: *const c_char,
    pub description: *const c_char,
    pub features: *const *const c_char,
}

// SAFETY: Static plugin descriptor strings and arrays are immutable process-lifetime C literals.
unsafe impl Sync for ClapPluginDescriptor {}

#[repr(C)]
pub struct ClapHost {
    pub clap_version: ClapVersion,
    pub host_data: *mut c_void,
    pub name: *const c_char,
    pub vendor: *const c_char,
    pub url: *const c_char,
    pub version: *const c_char,
    pub get_extension: Option<
        unsafe extern "C" fn(host: *const ClapHost, extension_id: *const c_char) -> *const c_void,
    >,
    pub request_restart: Option<unsafe extern "C" fn(host: *const ClapHost)>,
    pub request_process: Option<unsafe extern "C" fn(host: *const ClapHost)>,
    pub request_callback: Option<unsafe extern "C" fn(host: *const ClapHost)>,
}

#[repr(C)]
pub struct ClapPlugin {
    pub desc: *const ClapPluginDescriptor,
    pub plugin_data: *mut c_void,
    pub init: Option<unsafe extern "C" fn(plugin: *const ClapPlugin) -> bool>,
    pub destroy: Option<unsafe extern "C" fn(plugin: *const ClapPlugin)>,
    pub activate: Option<
        unsafe extern "C" fn(
            plugin: *const ClapPlugin,
            sample_rate: f64,
            min_frames_count: u32,
            max_frames_count: u32,
        ) -> bool,
    >,
    pub deactivate: Option<unsafe extern "C" fn(plugin: *const ClapPlugin)>,
    pub start_processing: Option<unsafe extern "C" fn(plugin: *const ClapPlugin) -> bool>,
    pub stop_processing: Option<unsafe extern "C" fn(plugin: *const ClapPlugin)>,
    pub reset: Option<unsafe extern "C" fn(plugin: *const ClapPlugin)>,
    pub process: Option<
        unsafe extern "C" fn(plugin: *const ClapPlugin, process: *const ClapProcess) -> i32,
    >,
    pub get_extension: Option<
        unsafe extern "C" fn(plugin: *const ClapPlugin, id: *const c_char) -> *const c_void,
    >,
    pub on_main_thread: Option<unsafe extern "C" fn(plugin: *const ClapPlugin)>,
}

#[repr(C)]
pub struct ClapPluginFactory {
    pub get_plugin_count:
        Option<unsafe extern "C" fn(factory: *const ClapPluginFactory) -> u32>,
    pub get_plugin_descriptor: Option<
        unsafe extern "C" fn(
            factory: *const ClapPluginFactory,
            index: u32,
        ) -> *const ClapPluginDescriptor,
    >,
    pub create_plugin: Option<
        unsafe extern "C" fn(
            factory: *const ClapPluginFactory,
            host: *const ClapHost,
            plugin_id: *const c_char,
        ) -> *const ClapPlugin,
    >,
}

// SAFETY: Factory vtables contain only stateless C ABI function pointers.
unsafe impl Sync for ClapPluginFactory {}

#[repr(C)]
pub struct ClapAudioPortInfo {
    pub id: u32,
    pub name: [u8; 256],
    pub flags: u32,
    pub channel_count: u32,
    pub port_type: *const c_char,
    pub in_place_pair: u32,
}

#[repr(C)]
pub struct ClapPluginAudioPorts {
    pub count: Option<unsafe extern "C" fn(plugin: *const ClapPlugin, is_input: bool) -> u32>,
    pub get: Option<
        unsafe extern "C" fn(
            plugin: *const ClapPlugin,
            index: u32,
            is_input: bool,
            info: *mut ClapAudioPortInfo,
        ) -> bool,
    >,
}

// SAFETY: Extension vtables contain only stateless C ABI function pointers.
unsafe impl Sync for ClapPluginAudioPorts {}

#[repr(C)]
pub struct ClapAudioBuffer {
    pub data32: *mut *mut f32,
    pub data64: *mut *mut f64,
    pub channel_count: u32,
    pub latency: u32,
    pub constant_mask: u64,
}

#[repr(C)]
pub struct ClapEventHeader {
    pub size: u32,
    pub time: u32,
    pub space_id: u16,
    pub type_: u16,
    pub flags: u32,
}

#[repr(C)]
pub struct ClapInputEvents {
    pub ctx: *mut c_void,
    pub size: Option<unsafe extern "C" fn(list: *const ClapInputEvents) -> u32>,
    pub get: Option<
        unsafe extern "C" fn(list: *const ClapInputEvents, index: u32) -> *const ClapEventHeader,
    >,
}

#[repr(C)]
pub struct ClapOutputEvents {
    pub ctx: *mut c_void,
    pub try_push: Option<
        unsafe extern "C" fn(
            list: *const ClapOutputEvents,
            event: *const ClapEventHeader,
        ) -> bool,
    >,
}

#[repr(C)]
pub struct ClapProcess {
    pub steady_time: i64,
    pub frames_count: u32,
    pub transport: *const c_void,
    pub audio_inputs: *const ClapAudioBuffer,
    pub audio_outputs: *const ClapAudioBuffer,
    pub audio_inputs_count: u32,
    pub audio_outputs_count: u32,
    pub in_events: *const ClapInputEvents,
    pub out_events: *const ClapOutputEvents,
}

/// Reported CLAP plugin identity metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginIdentity {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub clap_version: ClapVersion,
}

/// Summary of an audio port reported via `clap.audio-ports`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPortSummary {
    pub id: u32,
    pub name: String,
    pub channel_count: u32,
    pub is_main: bool,
}

fn resolve_target_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1) {
            if let Some(name) = ancestor.file_name().and_then(|n| n.to_str()) {
                if name == "debug" || name == "release" {
                    if let Some(target_dir) = ancestor.parent() {
                        return Some(target_dir.to_path_buf());
                    }
                }
            }
        }
    }
    std::env::current_dir()
        .ok()
        .map(|cwd| cwd.join("target"))
        .filter(|p| p.is_dir())
}

/// Resolves `<name>.dll` inside `<target_dir>/<profile>/examples/`.
///
/// Uses `$CARGO_TARGET_DIR` when set, otherwise infers the active Cargo target
/// directory from the running executable path. In release builds, falls back to
/// `<target_dir>/debug/examples/<name>.dll` because `cargo test` builds cdylib
/// examples under `debug/examples/`.
pub fn resolve_plugin_by_name(name: &str) -> Result<PathBuf, DspError> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(DspError::PluginError(format!(
            "invalid plugin name: '{name}'"
        )));
    }
    let base = resolve_target_dir()
        .ok_or_else(|| DspError::PluginError("missing CARGO_TARGET_DIR".into()))?;
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let primary = base.join(profile).join("examples").join(format!("{name}.dll"));
    if primary.is_file() {
        return Ok(primary);
    }
    if !cfg!(debug_assertions) {
        let debug_fallback = base.join("debug").join("examples").join(format!("{name}.dll"));
        if debug_fallback.is_file() {
            return Ok(debug_fallback);
        }
    }
    Err(DspError::PluginError(format!(
        "missing plugin: {name} ({})",
        primary.display()
    )))
}

#[cfg(windows)]
mod imp {
    use super::*;
    use core::ffi::CStr;
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::{Mutex, OnceLock};

    type Hmodule = isize;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(lpLibFileName: *const u16) -> Hmodule;
        fn GetProcAddress(hModule: Hmodule, lpProcName: *const u8) -> *const c_void;
        fn FreeLibrary(hModule: Hmodule) -> i32;
        fn GetLastError() -> u32;
    }

    struct LoadedLibrary {
        ref_count: usize,
        entry: *const ClapPluginEntry,
    }

    // SAFETY: Access to `LoadedLibrary` is serialized by `LIBRARY_REGISTRY` mutex and `entry`
    // points to static read-only `clap_entry` inside the loaded DLL until `FreeLibrary`.
    unsafe impl Send for LoadedLibrary {}

    fn registry() -> &'static Mutex<HashMap<Hmodule, LoadedLibrary>> {
        static REGISTRY: OnceLock<Mutex<HashMap<Hmodule, LoadedLibrary>>> = OnceLock::new();
        REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn acquire_library(path: &Path) -> Result<(Hmodule, *const ClapPluginEntry), DspError> {
        if !path.is_file() {
            return Err(DspError::PluginError(format!(
                "missing plugin: {}",
                path.display()
            )));
        }
        let path_str = path.to_str().ok_or_else(|| {
            DspError::PluginError(format!("non-UTF-8 plugin path: {}", path.display()))
        })?;
        let c_path = CString::new(path_str).map_err(|_| {
            DspError::PluginError(format!("interior NUL in plugin path: {}", path.display()))
        })?;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(core::iter::once(0))
            .collect();

        let mut map = registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // SAFETY: `wide` is NUL-terminated UTF-16 pointing to an existing file verified above.
        let hmodule = unsafe { LoadLibraryW(wide.as_ptr()) };
        if hmodule == 0 {
            // SAFETY: `GetLastError` reads the calling thread's Win32 error code.
            let err = unsafe { GetLastError() };
            return Err(DspError::PluginError(format!(
                "LoadLibraryW failed for {} (error {err})",
                path.display()
            )));
        }

        if let Some(existing) = map.get_mut(&hmodule) {
            existing.ref_count += 1;
            let entry = existing.entry;
            // Keep OS refcount at 1 so `release_library` frees on `ref_count == 0`.
            // SAFETY: `hmodule` was just returned by `LoadLibraryW` with refcount >= 2.
            unsafe {
                FreeLibrary(hmodule);
            }
            return Ok((hmodule, entry));
        }

        // SAFETY: `hmodule` is a valid loaded DLL handle and `c"clap_entry"` is NUL-terminated.
        let sym = unsafe { GetProcAddress(hmodule, c"clap_entry".as_ptr().cast()) };
        if sym.is_null() {
            // SAFETY: `hmodule` is valid and has no remaining instances.
            unsafe {
                FreeLibrary(hmodule);
            }
            return Err(DspError::PluginError(format!(
                "missing 'clap_entry' export in {}",
                path.display()
            )));
        }
        let entry_ptr = sym.cast::<ClapPluginEntry>();
        // SAFETY: `clap_entry` is an exported `ClapPluginEntry` static in the loaded DLL.
        let entry_ref = unsafe { &*entry_ptr };
        if entry_ref.clap_version.major < 1 {
            // SAFETY: `hmodule` is valid and `entry.init` was not called.
            unsafe {
                FreeLibrary(hmodule);
            }
            return Err(DspError::PluginError(format!(
                "unsupported CLAP version {}.{}.{} in {}",
                entry_ref.clap_version.major,
                entry_ref.clap_version.minor,
                entry_ref.clap_version.patch,
                path.display()
            )));
        }

        if let Some(init_fn) = entry_ref.init {
            // SAFETY: `entry_ref` passed version check and `c_path` is valid NUL-terminated UTF-8.
            let ok = unsafe { init_fn(c_path.as_ptr()) };
            if !ok {
                // SAFETY: `hmodule` is valid; `init` failed so `deinit` must not be called.
                unsafe {
                    FreeLibrary(hmodule);
                }
                return Err(DspError::PluginError(format!(
                    "clap_entry.init returned false for {}",
                    path.display()
                )));
            }
        }

        map.insert(
            hmodule,
            LoadedLibrary {
                ref_count: 1,
                entry: entry_ptr,
            },
        );
        Ok((hmodule, entry_ptr))
    }

    fn release_library(hmodule: Hmodule) {
        let mut map = registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(state) = map.get_mut(&hmodule) else {
            return;
        };
        state.ref_count = state.ref_count.saturating_sub(1);
        if state.ref_count == 0 {
            let entry = state.entry;
            map.remove(&hmodule);
            if !entry.is_null() {
                // SAFETY: `entry` remains valid while `hmodule` is still loaded and no instances remain.
                let entry_ref = unsafe { &*entry };
                if let Some(deinit_fn) = entry_ref.deinit {
                    // SAFETY: Refcount is zero under global registry mutex; safe to deinit before FreeLibrary.
                    unsafe {
                        deinit_fn();
                    }
                }
            }
            // SAFETY: `hmodule` is valid and all plugin instances from it are destroyed.
            unsafe {
                FreeLibrary(hmodule);
            }
        }
    }

    unsafe fn read_cstr_opt(ptr: *const c_char) -> String {
        if ptr.is_null() {
            return String::new();
        }
        // SAFETY: Caller guarantees `ptr` points to a valid NUL-terminated C string when non-null.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }

    unsafe extern "C" fn host_get_extension(
        _host: *const ClapHost,
        _extension_id: *const c_char,
    ) -> *const c_void {
        core::ptr::null()
    }

    unsafe extern "C" fn host_noop(_host: *const ClapHost) {}

    unsafe extern "C" fn empty_in_events_size(_list: *const ClapInputEvents) -> u32 {
        0
    }

    unsafe extern "C" fn empty_in_events_get(
        _list: *const ClapInputEvents,
        _index: u32,
    ) -> *const ClapEventHeader {
        core::ptr::null()
    }

    unsafe extern "C" fn empty_out_events_try_push(
        _list: *const ClapOutputEvents,
        _event: *const ClapEventHeader,
    ) -> bool {
        false
    }

    /// Loaded and managed CLAP plugin instance on Windows.
    pub struct ClapPluginInstance {
        hmodule: Hmodule,
        plugin: *const ClapPlugin,
        _host: Box<ClapHost>,
        identity: PluginIdentity,
        input_ports: Vec<AudioPortSummary>,
        output_ports: Vec<AudioPortSummary>,
        activated: bool,
        processing: bool,
        max_frames: usize,
        steady_time: i64,
        in_channels: Vec<Vec<f32>>,
        out_channels: Vec<Vec<f32>>,
        in_ptrs: Vec<*mut f32>,
        out_ptrs: Vec<*mut f32>,
    }

    impl ClapPluginInstance {
        /// Loads a CLAP plugin DLL/bundle from `path`, initializes it, and queries identity & ports.
        pub fn load(path: &Path) -> Result<Self, DspError> {
            let (hmodule, entry_ptr) = acquire_library(path)?;
            let res = Self::init_from_entry(hmodule, entry_ptr, path);
            if res.is_err() {
                release_library(hmodule);
            }
            res
        }

        fn init_from_entry(
            hmodule: Hmodule,
            entry_ptr: *const ClapPluginEntry,
            path: &Path,
        ) -> Result<Self, DspError> {
            // SAFETY: `entry_ptr` was validated non-null and initialized in `acquire_library`.
            let entry = unsafe { &*entry_ptr };
            let get_factory = entry.get_factory.ok_or_else(|| {
                DspError::PluginError(format!("clap_entry.get_factory is null in {}", path.display()))
            })?;
            // SAFETY: `CLAP_PLUGIN_FACTORY_ID` is NUL-terminated static bytes.
            let factory_raw = unsafe { get_factory(CLAP_PLUGIN_FACTORY_ID.as_ptr().cast()) };
            if factory_raw.is_null() {
                return Err(DspError::PluginError(format!(
                    "plugin does not expose clap.plugin-factory in {}",
                    path.display()
                )));
            }
            // SAFETY: `clap.plugin-factory` returns a valid `*const ClapPluginFactory`.
            let factory = unsafe { &*factory_raw.cast::<ClapPluginFactory>() };
            let get_count = factory.get_plugin_count.ok_or_else(|| {
                DspError::PluginError("factory.get_plugin_count is null".into())
            })?;
            let get_desc = factory.get_plugin_descriptor.ok_or_else(|| {
                DspError::PluginError("factory.get_plugin_descriptor is null".into())
            })?;
            let create_plugin = factory.create_plugin.ok_or_else(|| {
                DspError::PluginError("factory.create_plugin is null".into())
            })?;

            // SAFETY: `factory` is valid for the lifetime of the initialized entry.
            let count = unsafe { get_count(factory) };
            if count == 0 {
                return Err(DspError::PluginError(format!(
                    "plugin factory contains 0 plugins in {}",
                    path.display()
                )));
            }

            // SAFETY: Index 0 is `< count`.
            let desc_ptr = unsafe { get_desc(factory, 0) };
            if desc_ptr.is_null() {
                return Err(DspError::PluginError("get_plugin_descriptor(0) returned null".into()));
            }
            // SAFETY: `desc_ptr` points to a valid `ClapPluginDescriptor`.
            let desc = unsafe { &*desc_ptr };
            if desc.id.is_null() {
                return Err(DspError::PluginError("plugin descriptor id is null".into()));
            }

            // SAFETY: Descriptor string pointers are either null or valid NUL-terminated C strings.
            let identity = unsafe {
                PluginIdentity {
                    id: read_cstr_opt(desc.id),
                    name: read_cstr_opt(desc.name),
                    vendor: read_cstr_opt(desc.vendor),
                    version: read_cstr_opt(desc.version),
                    clap_version: desc.clap_version,
                }
            };

            let host = Box::new(ClapHost {
                clap_version: CLAP_VERSION_INIT,
                host_data: core::ptr::null_mut(),
                name: c"audio-dsp".as_ptr(),
                vendor: c"Broadsword".as_ptr(),
                url: c"https://broadsword.local".as_ptr(),
                version: c"0.1.0".as_ptr(),
                get_extension: Some(host_get_extension),
                request_restart: Some(host_noop),
                request_process: Some(host_noop),
                request_callback: Some(host_noop),
            });
            let host_ptr: *const ClapHost = &*host;

            // SAFETY: `host` is heap-pinned in `Box` and `desc.id` is valid NUL-terminated C string.
            let plugin_ptr = unsafe { create_plugin(factory, host_ptr, desc.id) };
            if plugin_ptr.is_null() {
                return Err(DspError::PluginError(format!(
                    "create_plugin returned null for '{}'",
                    identity.id
                )));
            }

            // SAFETY: `plugin_ptr` is a newly created valid `ClapPlugin`.
            let plugin_ref = unsafe { &*plugin_ptr };
            if let Some(init_fn) = plugin_ref.init {
                // SAFETY: `plugin_ptr` was just created and `host_ptr` remains alive.
                let ok = unsafe { init_fn(plugin_ptr) };
                if !ok {
                    if let Some(destroy_fn) = plugin_ref.destroy {
                        // SAFETY: `plugin_ptr` is valid; destroy before dropping host.
                        unsafe {
                            destroy_fn(plugin_ptr);
                        }
                    }
                    return Err(DspError::PluginError(format!(
                        "plugin.init returned false for '{}'",
                        identity.id
                    )));
                }
            }

            let (input_ports, output_ports) = Self::query_audio_ports(plugin_ptr);

            Ok(Self {
                hmodule,
                plugin: plugin_ptr,
                _host: host,
                identity,
                input_ports,
                output_ports,
                activated: false,
                processing: false,
                max_frames: 0,
                steady_time: 0,
                in_channels: Vec::new(),
                out_channels: Vec::new(),
                in_ptrs: Vec::new(),
                out_ptrs: Vec::new(),
            })
        }

        fn query_audio_ports(
            plugin_ptr: *const ClapPlugin,
        ) -> (Vec<AudioPortSummary>, Vec<AudioPortSummary>) {
            // SAFETY: `plugin_ptr` is initialized and valid.
            let plugin_ref = unsafe { &*plugin_ptr };
            let Some(get_ext) = plugin_ref.get_extension else {
                return (Vec::new(), Vec::new());
            };
            // SAFETY: `CLAP_EXT_AUDIO_PORTS` is NUL-terminated.
            let ext_raw = unsafe { get_ext(plugin_ptr, CLAP_EXT_AUDIO_PORTS.as_ptr().cast()) };
            if ext_raw.is_null() {
                return (Vec::new(), Vec::new());
            }
            // SAFETY: Extension pointer for `clap.audio-ports` points to `ClapPluginAudioPorts`.
            let ext = unsafe { &*ext_raw.cast::<ClapPluginAudioPorts>() };
            let (Some(count_fn), Some(get_fn)) = (ext.count, ext.get) else {
                return (Vec::new(), Vec::new());
            };

            let read_ports = |is_input: bool| -> Vec<AudioPortSummary> {
                // SAFETY: `plugin_ptr` is valid on main thread after `init`.
                let n = unsafe { count_fn(plugin_ptr, is_input) };
                let mut ports = Vec::with_capacity(n as usize);
                for i in 0..n {
                    let mut info = ClapAudioPortInfo {
                        id: 0,
                        name: [0; 256],
                        flags: 0,
                        channel_count: 0,
                        port_type: core::ptr::null(),
                        in_place_pair: CLAP_INVALID_ID,
                    };
                    // SAFETY: `info` is valid stack storage for `ClapAudioPortInfo`.
                    let ok = unsafe { get_fn(plugin_ptr, i, is_input, &mut info) };
                    if ok {
                        let nul_pos = info
                            .name
                            .iter()
                            .position(|&b| b == 0)
                            .unwrap_or(info.name.len());
                        let name = String::from_utf8_lossy(&info.name[..nul_pos]).into_owned();
                        ports.push(AudioPortSummary {
                            id: info.id,
                            name,
                            channel_count: info.channel_count,
                            is_main: (info.flags & CLAP_AUDIO_PORT_IS_MAIN) != 0,
                        });
                    }
                }
                ports
            };

            (read_ports(true), read_ports(false))
        }

        pub fn identity(&self) -> &PluginIdentity {
            &self.identity
        }

        pub fn input_ports(&self) -> &[AudioPortSummary] {
            &self.input_ports
        }

        pub fn output_ports(&self) -> &[AudioPortSummary] {
            &self.output_ports
        }

        /// Activates the plugin for processing with the specified sample rate and frame bounds.
        pub fn activate(
            &mut self,
            sample_rate: f64,
            min_frames: u32,
            max_frames: u32,
        ) -> Result<(), DspError> {
            if !sample_rate.is_finite() || sample_rate <= 0.0 || max_frames == 0 || min_frames > max_frames {
                return Err(DspError::InvalidConfig(
                    "invalid plugin activation sample_rate or frame bounds".into(),
                ));
            }
            if self.activated {
                self.deactivate();
            }

            let in_ch = self
                .input_ports
                .first()
                .map(|p| p.channel_count as usize)
                .unwrap_or(2)
                .max(1);
            let out_ch = self
                .output_ports
                .first()
                .map(|p| p.channel_count as usize)
                .unwrap_or(2)
                .max(1);

            self.in_channels = (0..in_ch).map(|_| vec![0.0; max_frames as usize]).collect();
            self.out_channels = (0..out_ch).map(|_| vec![0.0; max_frames as usize]).collect();
            self.in_ptrs = vec![core::ptr::null_mut(); in_ch];
            self.out_ptrs = vec![core::ptr::null_mut(); out_ch];
            self.max_frames = max_frames as usize;
            self.steady_time = 0;

            // SAFETY: `self.plugin` is initialized and not currently active.
            let plugin_ref = unsafe { &*self.plugin };
            if let Some(activate_fn) = plugin_ref.activate {
                // SAFETY: Plugin is initialized; sample_rate and frame bounds are valid.
                let ok = unsafe { activate_fn(self.plugin, sample_rate, min_frames, max_frames) };
                if !ok {
                    return Err(DspError::PluginError(format!(
                        "plugin.activate failed for '{}'",
                        self.identity.id
                    )));
                }
            }
            self.activated = true;
            Ok(())
        }

        /// Transitions an activated plugin into the processing state.
        pub fn start_processing(&mut self) -> Result<(), DspError> {
            if !self.activated {
                return Err(DspError::PluginError(
                    "cannot start_processing before activate".into(),
                ));
            }
            if self.processing {
                return Ok(());
            }
            // SAFETY: `self.plugin` is valid and activated.
            let plugin_ref = unsafe { &*self.plugin };
            if let Some(start_fn) = plugin_ref.start_processing {
                // SAFETY: Plugin is activated.
                let ok = unsafe { start_fn(self.plugin) };
                if !ok {
                    return Err(DspError::PluginError(format!(
                        "plugin.start_processing failed for '{}'",
                        self.identity.id
                    )));
                }
            }
            self.processing = true;
            Ok(())
        }

        /// Stops audio processing if active.
        pub fn stop_processing(&mut self) {
            if !self.processing {
                return;
            }
            // SAFETY: `self.plugin` is valid and currently processing.
            let plugin_ref = unsafe { &*self.plugin };
            if let Some(stop_fn) = plugin_ref.stop_processing {
                // SAFETY: Plugin is currently in processing state.
                unsafe {
                    stop_fn(self.plugin);
                }
            }
            self.processing = false;
        }

        /// Deactivates the plugin (stopping processing first if needed).
        pub fn deactivate(&mut self) {
            self.stop_processing();
            if !self.activated {
                return;
            }
            // SAFETY: `self.plugin` is valid and activated.
            let plugin_ref = unsafe { &*self.plugin };
            if let Some(deact_fn) = plugin_ref.deactivate {
                // SAFETY: Processing has stopped; plugin is activated.
                unsafe {
                    deact_fn(self.plugin);
                }
            }
            self.activated = false;
        }

        /// Processes an interleaved `Block` through the plugin using planar CLAP buffers.
        pub fn process_block(&mut self, block: &mut Block) -> Result<(), DspError> {
            if !self.activated {
                return Err(DspError::PluginError("plugin is not activated".into()));
            }
            if !self.processing {
                self.start_processing()?;
            }
            let frames = block.frames();
            let channels = block.channels();
            if frames > self.max_frames {
                return Err(DspError::BlockMismatch(format!(
                    "block frames ({frames}) exceed activated max_frames ({})",
                    self.max_frames
                )));
            }
            if channels != self.in_channels.len() || channels != self.out_channels.len() {
                return Err(DspError::BlockMismatch(format!(
                    "block channels ({channels}) do not match plugin ports (in={}, out={})",
                    self.in_channels.len(),
                    self.out_channels.len()
                )));
            }

            let samples = block.samples();
            for ch in 0..channels {
                let dst = &mut self.in_channels[ch][..frames];
                for f in 0..frames {
                    dst[f] = samples[f * channels + ch];
                }
                self.out_channels[ch][..frames].fill(0.0);
                self.in_ptrs[ch] = self.in_channels[ch].as_mut_ptr();
                self.out_ptrs[ch] = self.out_channels[ch].as_mut_ptr();
            }

            let audio_in = ClapAudioBuffer {
                data32: self.in_ptrs.as_mut_ptr(),
                data64: core::ptr::null_mut(),
                channel_count: channels as u32,
                latency: 0,
                constant_mask: 0,
            };
            let audio_out = ClapAudioBuffer {
                data32: self.out_ptrs.as_mut_ptr(),
                data64: core::ptr::null_mut(),
                channel_count: channels as u32,
                latency: 0,
                constant_mask: 0,
            };
            let in_events = ClapInputEvents {
                ctx: core::ptr::null_mut(),
                size: Some(empty_in_events_size),
                get: Some(empty_in_events_get),
            };
            let out_events = ClapOutputEvents {
                ctx: core::ptr::null_mut(),
                try_push: Some(empty_out_events_try_push),
            };
            let process_ctx = ClapProcess {
                steady_time: self.steady_time,
                frames_count: frames as u32,
                transport: core::ptr::null(),
                audio_inputs: &audio_in,
                audio_outputs: &audio_out,
                audio_inputs_count: 1,
                audio_outputs_count: 1,
                in_events: &in_events,
                out_events: &out_events,
            };

            // SAFETY: `self.plugin` is valid, activated, and processing.
            let plugin_ref = unsafe { &*self.plugin };
            let process_fn = plugin_ref.process.ok_or_else(|| {
                DspError::PluginError("plugin.process is null".into())
            })?;
            // SAFETY: Planar buffers and event vtables remain valid for the duration of `process_fn`.
            let status = unsafe { process_fn(self.plugin, &process_ctx) };
            if status == CLAP_PROCESS_ERROR {
                return Err(DspError::PluginError(format!(
                    "plugin.process returned CLAP_PROCESS_ERROR for '{}'",
                    self.identity.id
                )));
            }

            self.steady_time = self.steady_time.saturating_add(frames as i64);
            let out_samples = block.samples_mut();
            for f in 0..frames {
                for ch in 0..channels {
                    out_samples[f * channels + ch] = self.out_channels[ch][f];
                }
            }
            Ok(())
        }
    }

    impl Drop for ClapPluginInstance {
        fn drop(&mut self) {
            self.deactivate();
            if !self.plugin.is_null() {
                // SAFETY: `self.plugin` is valid and deactivated; `self._host` is still alive.
                let plugin_ref = unsafe { &*self.plugin };
                if let Some(destroy_fn) = plugin_ref.destroy {
                    // SAFETY: `_host` remains valid until after `destroy_fn` completes.
                    unsafe {
                        destroy_fn(self.plugin);
                    }
                }
                self.plugin = core::ptr::null();
            }
            // `_host` drops after this method finishes, then library refcount is released.
            release_library(self.hmodule);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    /// Non-Windows stub returning a clear unsupported error.
    pub struct ClapPluginInstance;

    impl ClapPluginInstance {
        pub fn load(_path: &Path) -> Result<Self, DspError> {
            Err(DspError::PluginError("CLAP host requires Windows".into()))
        }

        pub fn identity(&self) -> &PluginIdentity {
            unreachable!()
        }

        pub fn input_ports(&self) -> &[AudioPortSummary] {
            unreachable!()
        }

        pub fn output_ports(&self) -> &[AudioPortSummary] {
            unreachable!()
        }

        pub fn activate(
            &mut self,
            _sample_rate: f64,
            _min_frames: u32,
            _max_frames: u32,
        ) -> Result<(), DspError> {
            Err(DspError::PluginError("CLAP host requires Windows".into()))
        }

        pub fn start_processing(&mut self) -> Result<(), DspError> {
            Err(DspError::PluginError("CLAP host requires Windows".into()))
        }

        pub fn stop_processing(&mut self) {}

        pub fn deactivate(&mut self) {}

        pub fn process_block(&mut self, _block: &mut Block) -> Result<(), DspError> {
            Err(DspError::PluginError("CLAP host requires Windows".into()))
        }
    }
}

pub use imp::ClapPluginInstance;
