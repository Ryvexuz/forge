//! CLAP 1.2.x C-ABI types, NativeLocator SDK resolution, and Windows/Linux dynamic plugin host.

use crate::block::Block;
use crate::processor::DspError;
use core::ffi::{c_char, c_void};
use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Pinned CLAP ABI major version (`version.h`).
pub const CLAP_VERSION_MAJOR: u32 = 1;
/// Pinned CLAP ABI minor version (`version.h`).
pub const CLAP_VERSION_MINOR: u32 = 2;
/// Pinned CLAP ABI revision (`version.h`).
pub const CLAP_VERSION_REVISION: u32 = 11;

/// CLAP semantic version struct (`clap_version_t`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClapVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

/// Current CLAP ABI target version (`1.2.11`).
pub const CLAP_VERSION_INIT: ClapVersion = ClapVersion {
    major: CLAP_VERSION_MAJOR,
    minor: CLAP_VERSION_MINOR,
    patch: CLAP_VERSION_REVISION,
};

/// Returns `true` if the reported CLAP version is ABI-compatible (`major >= 1`).
#[inline]
pub const fn clap_version_is_compatible(version: ClapVersion) -> bool {
    version.major >= 1
}

// `process.h` status codes (`clap_process_status`)
pub const CLAP_PROCESS_ERROR: i32 = 0;
pub const CLAP_PROCESS_CONTINUE: i32 = 1;
pub const CLAP_PROCESS_CONTINUE_IF_NOT_QUIET: i32 = 2;
pub const CLAP_PROCESS_TAIL: i32 = 3;
pub const CLAP_PROCESS_SLEEP: i32 = 4;

// `string-sizes.h`
pub const CLAP_NAME_SIZE: usize = 256;
pub const CLAP_PATH_SIZE: usize = 1024;

// `id.h`
pub const CLAP_INVALID_ID: u32 = u32::MAX;

// `ext/audio-ports.h`
pub const CLAP_AUDIO_PORT_IS_MAIN: u32 = 1 << 0;
pub const CLAP_AUDIO_PORT_SUPPORTS_64BITS: u32 = 1 << 1;
pub const CLAP_AUDIO_PORT_PREFERS_64BITS: u32 = 1 << 2;
pub const CLAP_AUDIO_PORT_REQUIRES_COMMON_SAMPLE_SIZE: u32 = 1 << 3;

// `ext/params.h`
pub const CLAP_PARAM_IS_STEPPED: u32 = 1 << 0;
pub const CLAP_PARAM_IS_PERIODIC: u32 = 1 << 1;
pub const CLAP_PARAM_IS_HIDDEN: u32 = 1 << 2;
pub const CLAP_PARAM_IS_READONLY: u32 = 1 << 3;
pub const CLAP_PARAM_IS_BYPASS: u32 = 1 << 4;
pub const CLAP_PARAM_IS_AUTOMATABLE: u32 = 1 << 5;
pub const CLAP_PARAM_IS_AUTOMATABLE_PER_NOTE_ID: u32 = 1 << 6;
pub const CLAP_PARAM_IS_AUTOMATABLE_PER_KEY: u32 = 1 << 7;
pub const CLAP_PARAM_IS_AUTOMATABLE_PER_CHANNEL: u32 = 1 << 8;
pub const CLAP_PARAM_IS_AUTOMATABLE_PER_PORT: u32 = 1 << 9;
pub const CLAP_PARAM_IS_MODULATABLE: u32 = 1 << 10;
pub const CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID: u32 = 1 << 11;
pub const CLAP_PARAM_IS_MODULATABLE_PER_KEY: u32 = 1 << 12;
pub const CLAP_PARAM_IS_MODULATABLE_PER_CHANNEL: u32 = 1 << 13;
pub const CLAP_PARAM_IS_MODULATABLE_PER_PORT: u32 = 1 << 14;
pub const CLAP_PARAM_REQUIRES_PROCESS: u32 = 1 << 15;
pub const CLAP_PARAM_IS_ENUM: u32 = 1 << 16;

// `events.h`
pub const CLAP_CORE_EVENT_SPACE_ID: u16 = 0;
pub const CLAP_EVENT_IS_LIVE: u32 = 1 << 0;
pub const CLAP_EVENT_DONT_RECORD: u32 = 1 << 1;

pub const CLAP_EVENT_NOTE_ON: u16 = 0;
pub const CLAP_EVENT_NOTE_OFF: u16 = 1;
pub const CLAP_EVENT_NOTE_CHOKE: u16 = 2;
pub const CLAP_EVENT_NOTE_END: u16 = 3;
pub const CLAP_EVENT_NOTE_EXPRESSION: u16 = 4;
pub const CLAP_EVENT_PARAM_VALUE: u16 = 5;
pub const CLAP_EVENT_PARAM_MOD: u16 = 6;
pub const CLAP_EVENT_PARAM_GESTURE_BEGIN: u16 = 7;
pub const CLAP_EVENT_PARAM_GESTURE_END: u16 = 8;
pub const CLAP_EVENT_TRANSPORT: u16 = 9;
pub const CLAP_EVENT_MIDI: u16 = 10;
pub const CLAP_EVENT_MIDI_SYSEX: u16 = 11;
pub const CLAP_EVENT_MIDI2: u16 = 12;

// NUL-terminated CLAP factory & extension identifiers.
pub const CLAP_PLUGIN_FACTORY_ID: &[u8] = b"clap.plugin-factory\0";
pub const CLAP_EXT_AUDIO_PORTS: &[u8] = b"clap.audio-ports\0";
pub const CLAP_EXT_PARAMS: &[u8] = b"clap.params\0";
pub const CLAP_EXT_STATE: &[u8] = b"clap.state\0";
pub const CLAP_PORT_MONO: &[u8] = b"mono\0";
pub const CLAP_PORT_STEREO: &[u8] = b"stereo\0";

#[repr(C)]
pub struct ClapPluginEntry {
    pub clap_version: ClapVersion,
    pub init: Option<unsafe extern "C" fn(plugin_path: *const c_char) -> bool>,
    pub deinit: Option<unsafe extern "C" fn()>,
    pub get_factory: Option<unsafe extern "C" fn(factory_id: *const c_char) -> *const c_void>,
}

// `ClapPluginEntry` only contains `ClapVersion` and `Option<unsafe extern "C" fn(...)>`,
// so it is automatically `Send + Sync`. Host callers must still keep the owning `DynLib`
// alive across any call into its function pointers.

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

// SAFETY: When constructed in a plugin crate as a `static` (`examples/test_gain.rs`), all
// string/feature pointers point to immutable `'static` C-string literals. On the host side,
// `*const ClapPluginDescriptor` pointers returned by a plugin DLL are ONLY valid while the
// owning `DynLib` handle (`LoadedLibrary`) remains loaded; `ClapPluginInstance` immediately
// copies all descriptor strings into owned `PluginIdentity` fields before returning and pins
// `LoadedLibrary` until after plugin destruction.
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

// `ClapPluginFactory` contains only `Option<unsafe extern "C" fn(...)>` pointers (`Sync`).

#[repr(C)]
pub struct ClapAudioPortInfo {
    pub id: u32,
    pub name: [u8; CLAP_NAME_SIZE],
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

// `ClapPluginAudioPorts` contains only `Option<unsafe extern "C" fn(...)>` pointers (`Sync`).

#[repr(C)]
pub struct ClapHostAudioPorts {
    pub is_rescan_flag_supported:
        Option<unsafe extern "C" fn(host: *const ClapHost, flag: u32) -> bool>,
    pub rescan: Option<unsafe extern "C" fn(host: *const ClapHost, flags: u32)>,
}

// `ClapHostAudioPorts` contains only `Option<unsafe extern "C" fn(...)>` pointers (`Sync`).

#[repr(C)]
pub struct ClapParamInfo {
    pub id: u32,
    pub flags: u32,
    pub cookie: *mut c_void,
    pub name: [u8; CLAP_NAME_SIZE],
    pub module: [u8; CLAP_PATH_SIZE],
    pub min_value: f64,
    pub max_value: f64,
    pub default_value: f64,
}

#[repr(C)]
pub struct ClapPluginParams {
    pub count: Option<unsafe extern "C" fn(plugin: *const ClapPlugin) -> u32>,
    pub get_info: Option<
        unsafe extern "C" fn(
            plugin: *const ClapPlugin,
            param_index: u32,
            param_info: *mut ClapParamInfo,
        ) -> bool,
    >,
    pub get_value: Option<
        unsafe extern "C" fn(
            plugin: *const ClapPlugin,
            param_id: u32,
            out_value: *mut f64,
        ) -> bool,
    >,
    pub value_to_text: Option<
        unsafe extern "C" fn(
            plugin: *const ClapPlugin,
            param_id: u32,
            value: f64,
            out_buffer: *mut c_char,
            out_buffer_capacity: u32,
        ) -> bool,
    >,
    pub text_to_value: Option<
        unsafe extern "C" fn(
            plugin: *const ClapPlugin,
            param_id: u32,
            param_value_text: *const c_char,
            out_value: *mut f64,
        ) -> bool,
    >,
    pub flush: Option<
        unsafe extern "C" fn(
            plugin: *const ClapPlugin,
            in_events: *const ClapInputEvents,
            out_events: *const ClapOutputEvents,
        ),
    >,
}

// `ClapPluginParams` contains only `Option<unsafe extern "C" fn(...)>` pointers (`Sync`).

#[repr(C)]
pub struct ClapHostParams {
    pub rescan: Option<unsafe extern "C" fn(host: *const ClapHost, flags: u32)>,
    pub clear: Option<unsafe extern "C" fn(host: *const ClapHost, param_id: u32, flags: u32)>,
    pub request_flush: Option<unsafe extern "C" fn(host: *const ClapHost)>,
}

// `ClapHostParams` contains only `Option<unsafe extern "C" fn(...)>` pointers (`Sync`).

#[repr(C)]
pub struct ClapIStream {
    pub ctx: *mut c_void,
    pub read: Option<
        unsafe extern "C" fn(stream: *const ClapIStream, buffer: *mut c_void, size: u64) -> i64,
    >,
}

#[repr(C)]
pub struct ClapOStream {
    pub ctx: *mut c_void,
    pub write: Option<
        unsafe extern "C" fn(stream: *const ClapOStream, buffer: *const c_void, size: u64) -> i64,
    >,
}

#[repr(C)]
pub struct ClapPluginState {
    pub save: Option<
        unsafe extern "C" fn(plugin: *const ClapPlugin, stream: *const ClapOStream) -> bool,
    >,
    pub load: Option<
        unsafe extern "C" fn(plugin: *const ClapPlugin, stream: *const ClapIStream) -> bool,
    >,
}

// `ClapPluginState` contains only `Option<unsafe extern "C" fn(...)>` pointers (`Sync`).

#[repr(C)]
pub struct ClapHostState {
    pub mark_dirty: Option<unsafe extern "C" fn(host: *const ClapHost)>,
}

// `ClapHostState` contains only `Option<unsafe extern "C" fn(...)>` pointers (`Sync`).

#[repr(C)]
pub struct ClapAudioBuffer {
    pub data32: *mut *mut f32,
    pub data64: *mut *mut f64,
    pub channel_count: u32,
    pub latency: u32,
    pub constant_mask: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ClapEventHeader {
    pub size: u32,
    pub time: u32,
    pub space_id: u16,
    pub type_: u16,
    pub flags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ClapEventNote {
    pub header: ClapEventHeader,
    pub note_id: i32,
    pub port_index: i16,
    pub channel: i16,
    pub key: i16,
    pub velocity: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ClapEventParamValue {
    pub header: ClapEventHeader,
    pub param_id: u32,
    pub cookie: *mut c_void,
    pub note_id: i32,
    pub port_index: i16,
    pub channel: i16,
    pub key: i16,
    pub value: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ClapEventParamMod {
    pub header: ClapEventHeader,
    pub param_id: u32,
    pub cookie: *mut c_void,
    pub note_id: i32,
    pub port_index: i16,
    pub channel: i16,
    pub key: i16,
    pub amount: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ClapEventParamGesture {
    pub header: ClapEventHeader,
    pub param_id: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ClapEventMidi {
    pub header: ClapEventHeader,
    pub port_index: u16,
    pub data: [u8; 3],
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
    pub audio_outputs: *mut ClapAudioBuffer,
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
    pub flags: u32,
    pub port_type: String,
    pub in_place_pair: u32,
}

/// Safe summary of a parameter reported via `clap.params`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamInfo {
    pub id: u32,
    pub flags: u32,
    pub name: String,
    pub module: String,
    pub min_value: f64,
    pub max_value: f64,
    pub default_value: f64,
}

/// Safe CLAP event representation for host input/output event lists.
#[derive(Debug, Clone, PartialEq)]
pub enum ClapEvent {
    ParamValue {
        time: u32,
        param_id: u32,
        value: f64,
        note_id: i32,
        port_index: i16,
        channel: i16,
        key: i16,
        flags: u32,
    },
    ParamMod {
        time: u32,
        param_id: u32,
        amount: f64,
        note_id: i32,
        port_index: i16,
        channel: i16,
        key: i16,
        flags: u32,
    },
    ParamGestureBegin {
        time: u32,
        param_id: u32,
        flags: u32,
    },
    ParamGestureEnd {
        time: u32,
        param_id: u32,
        flags: u32,
    },
    NoteOn {
        time: u32,
        note_id: i32,
        port_index: i16,
        channel: i16,
        key: i16,
        velocity: f64,
        flags: u32,
    },
    NoteOff {
        time: u32,
        note_id: i32,
        port_index: i16,
        channel: i16,
        key: i16,
        velocity: f64,
        flags: u32,
    },
    Midi {
        time: u32,
        port_index: u16,
        data: [u8; 3],
        flags: u32,
    },
}

impl ClapEvent {
    /// Sample offset within the audio block (`clap_event_header_t.time`).
    #[inline]
    pub const fn time(&self) -> u32 {
        match *self {
            Self::ParamValue { time, .. }
            | Self::ParamMod { time, .. }
            | Self::ParamGestureBegin { time, .. }
            | Self::ParamGestureEnd { time, .. }
            | Self::NoteOn { time, .. }
            | Self::NoteOff { time, .. }
            | Self::Midi { time, .. } => time,
        }
    }
}

/// Locates the pinned CLAP native SDK root directory via `foundation::native::NativeLocator`.
pub fn resolve_clap_sdk_dir() -> Result<PathBuf, DspError> {
    resolve_from_manifest_or_cwd(NativeLib::Clap, option_env!("CARGO_MANIFEST_DIR"))
        .map_err(|e| DspError::PluginError(format!("failed to locate CLAP SDK: {e}")))
}

/// Locates the pinned CLAP C include directory (`<clap_sdk>/include`) and verifies `clap/clap.h` exists.
pub fn resolve_clap_include_dir() -> Result<PathBuf, DspError> {
    let sdk_dir = resolve_clap_sdk_dir()?;
    let include_dir = sdk_dir.join("include");
    if !include_dir.join("clap").join("clap.h").is_file() {
        return Err(DspError::PluginError(format!(
            "missing clap/clap.h under {}",
            include_dir.display()
        )));
    }
    Ok(include_dir)
}

fn resolve_target_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(dir);
        return std::fs::canonicalize(&p)
            .ok()
            .or_else(|| std::path::absolute(&p).ok())
            .or(Some(p));
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1) {
            if let Some(name) = ancestor.file_name().and_then(|n| n.to_str())
                && (name == "debug" || name == "release")
                && let Some(target_dir) = ancestor.parent()
            {
                return Some(target_dir.to_path_buf());
            }
        }
    }
    std::env::current_dir()
        .ok()
        .map(|cwd| cwd.join("target"))
        .filter(|p| p.is_dir())
}

const MAX_CLAP_DISCOVERY_DEPTH: usize = 16;

fn push_unique_path(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !path.as_os_str().is_empty() && !out.iter().any(|existing| existing == &path) {
        out.push(path);
    }
}

fn clap_search_paths_with_env<F>(mut env_fn: F) -> Vec<PathBuf>
where
    F: FnMut(&str) -> Option<OsString>,
{
    let mut dirs = Vec::new();
    if let Some(clap_path) = env_fn("CLAP_PATH").filter(|v| !v.is_empty()) {
        for dir in std::env::split_paths(&clap_path) {
            if dir.is_absolute() {
                push_unique_path(&mut dirs, dir);
            }
        }
    }

    #[cfg(windows)]
    {
        if let Some(common) = env_fn("COMMONPROGRAMFILES")
            .or_else(|| env_fn("CommonProgramFiles"))
            .filter(|v| !v.is_empty())
        {
            push_unique_path(&mut dirs, PathBuf::from(common).join("CLAP"));
        }
        if let Some(local_app_data) = env_fn("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            push_unique_path(
                &mut dirs,
                PathBuf::from(local_app_data)
                    .join("Programs")
                    .join("Common")
                    .join("CLAP"),
            );
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(home) = env_fn("HOME").filter(|v| !v.is_empty()) {
            push_unique_path(&mut dirs, PathBuf::from(home).join(".clap"));
        }
        push_unique_path(&mut dirs, PathBuf::from("/usr/lib/clap"));
    }

    #[cfg(target_os = "macos")]
    {
        push_unique_path(&mut dirs, PathBuf::from("/Library/Audio/Plug-Ins/CLAP"));
        if let Some(home) = env_fn("HOME").filter(|v| !v.is_empty()) {
            push_unique_path(
                &mut dirs,
                PathBuf::from(home)
                    .join("Library")
                    .join("Audio")
                    .join("Plug-Ins")
                    .join("CLAP"),
            );
        }
    }

    dirs
}

/// Returns the standard CLAP plugin search directories in lookup order:
/// absolute entries from `CLAP_PATH`, followed by OS default locations
/// (`~/.clap` and `/usr/lib/clap` on Linux; `%COMMONPROGRAMFILES%\CLAP` and
/// `%LOCALAPPDATA%\Programs\Common\CLAP` on Windows; `/Library/Audio/Plug-Ins/CLAP`
/// and `~/Library/Audio/Plug-Ins/CLAP` on macOS, though macOS `.clap` bundle
/// directories are not yet loaded by this host).
pub fn clap_search_paths() -> Vec<PathBuf> {
    clap_search_paths_with_env(|key| std::env::var_os(key))
}

fn has_clap_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    #[cfg(windows)]
    {
        ext.eq_ignore_ascii_case("clap")
    }
    #[cfg(not(windows))]
    {
        ext == "clap"
    }
}

#[cfg(any(windows, test))]
fn strip_windows_verbatim_str(s: &str) -> Option<String> {
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        return Some(format!(r"\\{unc}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return Some(rest.to_string());
    }
    None
}

fn absolutize_as_found(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        if let Some(stripped) = abs.to_str().and_then(strip_windows_verbatim_str) {
            return PathBuf::from(stripped);
        }
    }
    abs
}

#[derive(Default)]
struct ClapDiscoveryState {
    visited_dirs: HashSet<PathBuf>,
    seen_real_paths: HashSet<PathBuf>,
    found: Vec<PathBuf>,
    all_entries: Vec<PathBuf>,
    scanned_dirs: usize,
}

fn collect_clap_plugins_recursive(dir: &Path, depth: usize, state: &mut ClapDiscoveryState) {
    if depth > MAX_CLAP_DISCOVERY_DEPTH {
        return;
    }
    let Ok(canon_dir) = std::fs::canonicalize(dir) else {
        return;
    };
    if !canon_dir.is_dir() || !state.visited_dirs.insert(canon_dir) {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    state.scanned_dirs += 1;
    let mut entries: Vec<PathBuf> = read_dir
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    entries.sort();

    for entry in entries {
        if has_clap_extension(&entry) && entry.is_file() {
            let as_found = absolutize_as_found(&entry);
            state.all_entries.push(as_found.clone());
            let real_path = std::fs::canonicalize(&entry).unwrap_or_else(|_| as_found.clone());
            if state.seen_real_paths.insert(real_path) {
                state.found.push(as_found);
            }
        } else if entry.is_dir() {
            collect_clap_plugins_recursive(&entry, depth + 1, state);
        }
    }
}

fn walk_clap_plugins(search_dirs: &[PathBuf]) -> ClapDiscoveryState {
    let mut state = ClapDiscoveryState::default();
    for dir in search_dirs {
        collect_clap_plugins_recursive(dir, 0, &mut state);
    }
    state
}

fn discover_clap_plugins_with_stats(search_dirs: &[PathBuf]) -> (Vec<PathBuf>, usize) {
    let state = walk_clap_plugins(search_dirs);
    (state.found, state.scanned_dirs)
}

/// Recursively discovers `.clap` plugin files under `search_dirs` in deterministic order.
pub fn discover_clap_plugins_in(search_dirs: &[PathBuf]) -> Vec<PathBuf> {
    discover_clap_plugins_with_stats(search_dirs).0
}

/// Recursively discovers `.clap` plugin files across all standard [`clap_search_paths`].
pub fn discover_clap_plugins() -> Vec<PathBuf> {
    discover_clap_plugins_in(&clap_search_paths())
}

fn example_candidate_filenames(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        vec![format!("{name}.dll"), format!("{name}.clap")]
    }
    #[cfg(unix)]
    {
        let mut names = vec![
            format!(
                "{}{name}{}",
                std::env::consts::DLL_PREFIX,
                std::env::consts::DLL_SUFFIX
            ),
            format!("{name}.clap"),
            format!("{name}{}", std::env::consts::DLL_SUFFIX),
            format!("{}{name}.clap", std::env::consts::DLL_PREFIX),
        ];
        names.dedup();
        names
    }
    #[cfg(not(any(windows, unix)))]
    {
        vec![format!("{name}.clap")]
    }
}

fn clap_file_matches_name(path: &Path, name: &str) -> bool {
    let stem_match = path
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| {
            #[cfg(windows)]
            {
                stem.eq_ignore_ascii_case(name)
            }
            #[cfg(not(windows))]
            {
                stem == name
            }
        });
    if stem_match {
        return true;
    }
    path.file_name()
        .and_then(|f| f.to_str())
        .is_some_and(|file_name| {
            #[cfg(windows)]
            {
                file_name.eq_ignore_ascii_case(name)
            }
            #[cfg(not(windows))]
            {
                file_name == name
            }
        })
}

fn resolve_plugin_by_name_in(
    name: &str,
    target_dir: Option<&Path>,
    search_dirs: &[PathBuf],
) -> Result<PathBuf, DspError> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
    {
        return Err(DspError::PluginError(format!(
            "invalid plugin name: '{name}'"
        )));
    }

    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let candidates = example_candidate_filenames(name);
    let mut primary_display: Option<PathBuf> = None;

    if let Some(base) = target_dir {
        let primary_dir = base.join(profile).join("examples");
        if let Some(first) = candidates.first() {
            primary_display = Some(primary_dir.join(first));
        }
        for filename in &candidates {
            let candidate = primary_dir.join(filename);
            if candidate.is_file() {
                return Ok(absolutize_as_found(&candidate));
            }
        }
        if !cfg!(debug_assertions) {
            let debug_dir = base.join("debug").join("examples");
            for filename in &candidates {
                let candidate = debug_dir.join(filename);
                if candidate.is_file() {
                    return Ok(absolutize_as_found(&candidate));
                }
            }
        }
    }

    for candidate in walk_clap_plugins(search_dirs).all_entries {
        if clap_file_matches_name(&candidate, name) {
            return Ok(candidate);
        }
    }

    if let Some(primary) = primary_display {
        Err(DspError::PluginError(format!(
            "missing plugin: {name} ({})",
            primary.display()
        )))
    } else {
        Err(DspError::PluginError(format!(
            "missing plugin: {name} (CARGO_TARGET_DIR unset and not found in CLAP search paths)"
        )))
    }
}

/// Resolves a CLAP plugin library by name.
///
/// Checks Cargo's `<target_dir>/<profile>/examples/` directory first (using the
/// platform shared-library naming: `<name>.dll` / `<name>.clap` on Windows,
/// `lib<name>.so` / `<name>.clap` / `<name>.so` on Linux, and falling back to
/// `debug/examples/` in release builds), then recursively searches standard CLAP
/// plugin paths (`CLAP_PATH`, `~/.clap`, `/usr/lib/clap` on Linux; `CLAP_PATH`,
/// `%COMMONPROGRAMFILES%\CLAP`, `%LOCALAPPDATA%\Programs\Common\CLAP` on Windows).
pub fn resolve_plugin_by_name(name: &str) -> Result<PathBuf, DspError> {
    let target_dir = resolve_target_dir();
    let search_dirs = clap_search_paths();
    resolve_plugin_by_name_in(name, target_dir.as_deref(), &search_dirs)
}

#[cfg(any(windows, unix))]
mod imp {
    use super::*;
    use core::ffi::CStr;
    use core::mem::size_of;
    use foundation::dynlib::DynLib;
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::sync::{Mutex, OnceLock};

    struct LoadedLibrary {
        _lib: DynLib,
        ref_count: usize,
        entry: *const ClapPluginEntry,
    }

    // SAFETY: Access to `LoadedLibrary` is serialized by `LIBRARY_REGISTRY` mutex; `DynLib` owns
    // the OS module handle and `entry` points to its exported `clap_entry` symbol while `lib`
    // remains alive inside `LIBRARY_REGISTRY`.
    unsafe impl Send for LoadedLibrary {}

    fn registry() -> &'static Mutex<HashMap<usize, LoadedLibrary>> {
        static REGISTRY: OnceLock<Mutex<HashMap<usize, LoadedLibrary>>> = OnceLock::new();
        REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn acquire_library(path: &Path) -> Result<(usize, *const ClapPluginEntry), DspError> {
        let path_str = path.to_str().ok_or_else(|| {
            DspError::PluginError(format!("non-UTF-8 plugin path: {}", path.display()))
        })?;
        let c_path = CString::new(path_str).map_err(|_| {
            DspError::PluginError(format!("interior NUL in plugin path: {}", path.display()))
        })?;

        let mut map = registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // `DynLib::open_path` enforces an explicit absolute, canonicalized regular file path and
        // loads via `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)`
        // on Windows or `dlopen(..., RTLD_NOW | RTLD_LOCAL)` on Unix.
        let lib = DynLib::open_path(path).map_err(|e| {
            DspError::PluginError(format!("failed to load CLAP plugin {}: {e}", path.display()))
        })?;
        // SAFETY: `lib` is live and owns an active OS module handle.
        let module_key = unsafe { lib.raw_handle() } as usize;

        if let Some(existing) = map.get_mut(&module_key) {
            existing.ref_count += 1;
            let entry = existing.entry;
            // Drop `lib` so OS refcount stays at 1 owned by `existing._lib` until `ref_count == 0`.
            drop(lib);
            return Ok((module_key, entry));
        }

        // SAFETY: `clap_entry` is an exported `ClapPluginEntry` static data symbol in the CLAP library.
        let entry_ptr: *const ClapPluginEntry = unsafe { lib.symbol(c"clap_entry") }.map_err(|e| {
            DspError::PluginError(format!(
                "missing 'clap_entry' export in {}: {e}",
                path.display()
            ))
        })?;
        if entry_ptr.is_null() {
            return Err(DspError::PluginError(format!(
                "null 'clap_entry' export in {}",
                path.display()
            )));
        }
        // SAFETY: `clap_entry` is a valid exported `ClapPluginEntry` static owned by `lib`.
        let entry_ref = unsafe { &*entry_ptr };
        if !clap_version_is_compatible(entry_ref.clap_version) {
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
                return Err(DspError::PluginError(format!(
                    "clap_entry.init returned false for {}",
                    path.display()
                )));
            }
        }

        map.insert(
            module_key,
            LoadedLibrary {
                _lib: lib,
                ref_count: 1,
                entry: entry_ptr,
            },
        );
        Ok((module_key, entry_ptr))
    }

    fn release_library(module_key: usize) {
        let mut map = registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(state) = map.get_mut(&module_key) else {
            return;
        };
        state.ref_count = state.ref_count.saturating_sub(1);
        if state.ref_count == 0 {
            let loaded = map.remove(&module_key);
            if let Some(loaded) = loaded {
                if !loaded.entry.is_null() {
                    // SAFETY: `entry` remains valid while `loaded.lib` is still loaded and no instances remain.
                    let entry_ref = unsafe { &*loaded.entry };
                    if let Some(deinit_fn) = entry_ref.deinit {
                        // SAFETY: Refcount is zero under global registry mutex; safe to deinit before `loaded.lib` drops.
                        unsafe {
                            deinit_fn();
                        }
                    }
                }
                // `loaded._lib` (`DynLib`) drops here, calling `FreeLibrary` on Windows or `dlclose` on Unix.
                drop(loaded);
            }
        }
    }

    struct LibraryGuard(usize);

    impl Drop for LibraryGuard {
        fn drop(&mut self) {
            release_library(self.0);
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

    fn read_fixed_cstr(buf: &[u8]) -> String {
        let nul_pos = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..nul_pos]).into_owned()
    }

    unsafe extern "C" fn host_audio_ports_is_rescan_flag_supported(
        _host: *const ClapHost,
        _flag: u32,
    ) -> bool {
        false
    }

    unsafe extern "C" fn host_audio_ports_rescan(_host: *const ClapHost, _flags: u32) {}

    static HOST_AUDIO_PORTS: ClapHostAudioPorts = ClapHostAudioPorts {
        is_rescan_flag_supported: Some(host_audio_ports_is_rescan_flag_supported),
        rescan: Some(host_audio_ports_rescan),
    };

    unsafe extern "C" fn host_params_rescan(_host: *const ClapHost, _flags: u32) {}

    unsafe extern "C" fn host_params_clear(
        _host: *const ClapHost,
        _param_id: u32,
        _flags: u32,
    ) {
    }

    unsafe extern "C" fn host_params_request_flush(_host: *const ClapHost) {}

    static HOST_PARAMS: ClapHostParams = ClapHostParams {
        rescan: Some(host_params_rescan),
        clear: Some(host_params_clear),
        request_flush: Some(host_params_request_flush),
    };

    unsafe extern "C" fn host_state_mark_dirty(_host: *const ClapHost) {}

    static HOST_STATE: ClapHostState = ClapHostState {
        mark_dirty: Some(host_state_mark_dirty),
    };

    unsafe extern "C" fn host_get_extension(
        _host: *const ClapHost,
        extension_id: *const c_char,
    ) -> *const c_void {
        if extension_id.is_null() {
            return core::ptr::null();
        }
        // SAFETY: Plugin passes a valid NUL-terminated extension identifier string.
        let id_bytes = unsafe { CStr::from_ptr(extension_id) }.to_bytes_with_nul();
        if id_bytes == CLAP_EXT_AUDIO_PORTS {
            (&raw const HOST_AUDIO_PORTS).cast()
        } else if id_bytes == CLAP_EXT_PARAMS {
            (&raw const HOST_PARAMS).cast()
        } else if id_bytes == CLAP_EXT_STATE {
            (&raw const HOST_STATE).cast()
        } else {
            core::ptr::null()
        }
    }

    unsafe extern "C" fn host_noop(_host: *const ClapHost) {}

    #[repr(C)]
    #[derive(Clone, Copy)]
    union RawClapEvent {
        header: ClapEventHeader,
        param_value: ClapEventParamValue,
        param_mod: ClapEventParamMod,
        param_gesture: ClapEventParamGesture,
        note: ClapEventNote,
        midi: ClapEventMidi,
    }

    fn encode_raw_event(event: &ClapEvent, param_cookies: &HashMap<u32, *mut c_void>) -> RawClapEvent {
        match *event {
            ClapEvent::ParamValue {
                time,
                param_id,
                value,
                note_id,
                port_index,
                channel,
                key,
                flags,
            } => RawClapEvent {
                param_value: ClapEventParamValue {
                    header: ClapEventHeader {
                        size: size_of::<ClapEventParamValue>() as u32,
                        time,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_PARAM_VALUE,
                        flags,
                    },
                    param_id,
                    cookie: param_cookies
                        .get(&param_id)
                        .copied()
                        .unwrap_or(core::ptr::null_mut()),
                    note_id,
                    port_index,
                    channel,
                    key,
                    value,
                },
            },
            ClapEvent::ParamMod {
                time,
                param_id,
                amount,
                note_id,
                port_index,
                channel,
                key,
                flags,
            } => RawClapEvent {
                param_mod: ClapEventParamMod {
                    header: ClapEventHeader {
                        size: size_of::<ClapEventParamMod>() as u32,
                        time,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_PARAM_MOD,
                        flags,
                    },
                    param_id,
                    cookie: param_cookies
                        .get(&param_id)
                        .copied()
                        .unwrap_or(core::ptr::null_mut()),
                    note_id,
                    port_index,
                    channel,
                    key,
                    amount,
                },
            },
            ClapEvent::ParamGestureBegin {
                time,
                param_id,
                flags,
            } => RawClapEvent {
                param_gesture: ClapEventParamGesture {
                    header: ClapEventHeader {
                        size: size_of::<ClapEventParamGesture>() as u32,
                        time,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_PARAM_GESTURE_BEGIN,
                        flags,
                    },
                    param_id,
                },
            },
            ClapEvent::ParamGestureEnd {
                time,
                param_id,
                flags,
            } => RawClapEvent {
                param_gesture: ClapEventParamGesture {
                    header: ClapEventHeader {
                        size: size_of::<ClapEventParamGesture>() as u32,
                        time,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_PARAM_GESTURE_END,
                        flags,
                    },
                    param_id,
                },
            },
            ClapEvent::NoteOn {
                time,
                note_id,
                port_index,
                channel,
                key,
                velocity,
                flags,
            } => RawClapEvent {
                note: ClapEventNote {
                    header: ClapEventHeader {
                        size: size_of::<ClapEventNote>() as u32,
                        time,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_NOTE_ON,
                        flags,
                    },
                    note_id,
                    port_index,
                    channel,
                    key,
                    velocity,
                },
            },
            ClapEvent::NoteOff {
                time,
                note_id,
                port_index,
                channel,
                key,
                velocity,
                flags,
            } => RawClapEvent {
                note: ClapEventNote {
                    header: ClapEventHeader {
                        size: size_of::<ClapEventNote>() as u32,
                        time,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_NOTE_OFF,
                        flags,
                    },
                    note_id,
                    port_index,
                    channel,
                    key,
                    velocity,
                },
            },
            ClapEvent::Midi {
                time,
                port_index,
                data,
                flags,
            } => RawClapEvent {
                midi: ClapEventMidi {
                    header: ClapEventHeader {
                        size: size_of::<ClapEventMidi>() as u32,
                        time,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_MIDI,
                        flags,
                    },
                    port_index,
                    data,
                },
            },
        }
    }

    unsafe fn decode_raw_event(header_ptr: *const ClapEventHeader) -> Option<ClapEvent> {
        if header_ptr.is_null() {
            return None;
        }
        // SAFETY: `header_ptr` points to a readable `ClapEventHeader` passed to `try_push`.
        let header = unsafe { core::ptr::read_unaligned(header_ptr) };
        if header.space_id != CLAP_CORE_EVENT_SPACE_ID {
            return None;
        }
        let sz = header.size as usize;
        match header.type_ {
            CLAP_EVENT_PARAM_VALUE if sz >= size_of::<ClapEventParamValue>() => {
                // SAFETY: Size verified >= `size_of::<ClapEventParamValue>()`.
                let ev = unsafe {
                    core::ptr::read_unaligned(header_ptr.cast::<ClapEventParamValue>())
                };
                Some(ClapEvent::ParamValue {
                    time: ev.header.time,
                    param_id: ev.param_id,
                    value: ev.value,
                    note_id: ev.note_id,
                    port_index: ev.port_index,
                    channel: ev.channel,
                    key: ev.key,
                    flags: ev.header.flags,
                })
            }
            CLAP_EVENT_PARAM_MOD if sz >= size_of::<ClapEventParamMod>() => {
                // SAFETY: Size verified >= `size_of::<ClapEventParamMod>()`.
                let ev = unsafe {
                    core::ptr::read_unaligned(header_ptr.cast::<ClapEventParamMod>())
                };
                Some(ClapEvent::ParamMod {
                    time: ev.header.time,
                    param_id: ev.param_id,
                    amount: ev.amount,
                    note_id: ev.note_id,
                    port_index: ev.port_index,
                    channel: ev.channel,
                    key: ev.key,
                    flags: ev.header.flags,
                })
            }
            CLAP_EVENT_PARAM_GESTURE_BEGIN if sz >= size_of::<ClapEventParamGesture>() => {
                // SAFETY: Size verified >= `size_of::<ClapEventParamGesture>()`.
                let ev = unsafe {
                    core::ptr::read_unaligned(header_ptr.cast::<ClapEventParamGesture>())
                };
                Some(ClapEvent::ParamGestureBegin {
                    time: ev.header.time,
                    param_id: ev.param_id,
                    flags: ev.header.flags,
                })
            }
            CLAP_EVENT_PARAM_GESTURE_END if sz >= size_of::<ClapEventParamGesture>() => {
                // SAFETY: Size verified >= `size_of::<ClapEventParamGesture>()`.
                let ev = unsafe {
                    core::ptr::read_unaligned(header_ptr.cast::<ClapEventParamGesture>())
                };
                Some(ClapEvent::ParamGestureEnd {
                    time: ev.header.time,
                    param_id: ev.param_id,
                    flags: ev.header.flags,
                })
            }
            CLAP_EVENT_NOTE_ON if sz >= size_of::<ClapEventNote>() => {
                // SAFETY: Size verified >= `size_of::<ClapEventNote>()`.
                let ev = unsafe { core::ptr::read_unaligned(header_ptr.cast::<ClapEventNote>()) };
                Some(ClapEvent::NoteOn {
                    time: ev.header.time,
                    note_id: ev.note_id,
                    port_index: ev.port_index,
                    channel: ev.channel,
                    key: ev.key,
                    velocity: ev.velocity,
                    flags: ev.header.flags,
                })
            }
            CLAP_EVENT_NOTE_OFF if sz >= size_of::<ClapEventNote>() => {
                // SAFETY: Size verified >= `size_of::<ClapEventNote>()`.
                let ev = unsafe { core::ptr::read_unaligned(header_ptr.cast::<ClapEventNote>()) };
                Some(ClapEvent::NoteOff {
                    time: ev.header.time,
                    note_id: ev.note_id,
                    port_index: ev.port_index,
                    channel: ev.channel,
                    key: ev.key,
                    velocity: ev.velocity,
                    flags: ev.header.flags,
                })
            }
            CLAP_EVENT_MIDI if sz >= size_of::<ClapEventMidi>() => {
                // SAFETY: Size verified >= `size_of::<ClapEventMidi>()`.
                let ev = unsafe { core::ptr::read_unaligned(header_ptr.cast::<ClapEventMidi>()) };
                Some(ClapEvent::Midi {
                    time: ev.header.time,
                    port_index: ev.port_index,
                    data: ev.data,
                    flags: ev.header.flags,
                })
            }
            _ => None,
        }
    }

    struct InputEventsCtx {
        events: Vec<RawClapEvent>,
    }

    unsafe extern "C" fn in_events_size(list: *const ClapInputEvents) -> u32 {
        if list.is_null() {
            return 0;
        }
        // SAFETY: `list` points to our `ClapInputEvents` whose `ctx` is `&InputEventsCtx`.
        let ctx_ptr = unsafe { (*list).ctx.cast::<InputEventsCtx>() };
        if ctx_ptr.is_null() {
            return 0;
        }
        // SAFETY: Shared access for the duration of `process` / `flush`.
        unsafe { (*ctx_ptr).events.len() as u32 }
    }

    unsafe extern "C" fn in_events_get(
        list: *const ClapInputEvents,
        index: u32,
    ) -> *const ClapEventHeader {
        if list.is_null() {
            return core::ptr::null();
        }
        // SAFETY: `list` points to our `ClapInputEvents` whose `ctx` is `&InputEventsCtx`.
        let ctx_ptr = unsafe { (*list).ctx.cast::<InputEventsCtx>() };
        if ctx_ptr.is_null() {
            return core::ptr::null();
        }
        // SAFETY: Shared access for the duration of `process` / `flush`.
        let events = unsafe { &(*ctx_ptr).events };
        match events.get(index as usize) {
            Some(raw) => &raw const raw.header,
            None => core::ptr::null(),
        }
    }

    struct OutputEventsCtx {
        events: Vec<ClapEvent>,
    }

    unsafe extern "C" fn out_events_try_push(
        list: *const ClapOutputEvents,
        event: *const ClapEventHeader,
    ) -> bool {
        if list.is_null() || event.is_null() {
            return false;
        }
        // SAFETY: `list` points to our `ClapOutputEvents` whose `ctx` is `&mut OutputEventsCtx`.
        let ctx_ptr = unsafe { (*list).ctx.cast::<OutputEventsCtx>() };
        if ctx_ptr.is_null() {
            return false;
        }
        // SAFETY: `event` is a valid CLAP event header for the duration of `try_push`.
        if let Some(decoded) = unsafe { decode_raw_event(event) } {
            // SAFETY: Exclusive access for the duration of `try_push`.
            unsafe {
                (*ctx_ptr).events.push(decoded);
            }
            true
        } else {
            false
        }
    }

    struct OStreamCtx {
        data: Vec<u8>,
    }

    unsafe extern "C" fn ostream_write(
        stream: *const ClapOStream,
        buffer: *const c_void,
        size: u64,
    ) -> i64 {
        if stream.is_null() {
            return -1;
        }
        if size == 0 {
            return 0;
        }
        if buffer.is_null() {
            return -1;
        }
        // SAFETY: `stream` points to our `ClapOStream` whose `ctx` is `&mut OStreamCtx`.
        let ctx_ptr = unsafe { (*stream).ctx.cast::<OStreamCtx>() };
        if ctx_ptr.is_null() {
            return -1;
        }
        let Ok(len) = usize::try_from(size) else {
            return -1;
        };
        let chunk = len.min(i64::MAX as usize);
        // SAFETY: `buffer` is valid for `chunk` readable bytes per `clap_ostream.write`.
        let bytes = unsafe { core::slice::from_raw_parts(buffer.cast::<u8>(), chunk) };
        // SAFETY: Exclusive access for the duration of `clap.state.save`.
        unsafe {
            (*ctx_ptr).data.extend_from_slice(bytes);
        }
        chunk as i64
    }

    struct IStreamCtx<'a> {
        data: &'a [u8],
        pos: usize,
    }

    unsafe extern "C" fn istream_read(
        stream: *const ClapIStream,
        buffer: *mut c_void,
        size: u64,
    ) -> i64 {
        if stream.is_null() {
            return -1;
        }
        if size == 0 {
            return 0;
        }
        if buffer.is_null() {
            return -1;
        }
        // SAFETY: `stream` points to our `ClapIStream` whose `ctx` is `&mut IStreamCtx`.
        let ctx_ptr = unsafe { (*stream).ctx.cast::<IStreamCtx<'_>>() };
        if ctx_ptr.is_null() {
            return -1;
        }
        // SAFETY: Exclusive access for the duration of `clap.state.load`.
        let ctx = unsafe { &mut *ctx_ptr };
        let remaining = ctx.data.len().saturating_sub(ctx.pos);
        if remaining == 0 {
            return 0;
        }
        let want = usize::try_from(size)
            .unwrap_or(usize::MAX)
            .min(i64::MAX as usize);
        let to_copy = remaining.min(want);
        // SAFETY: `buffer` is valid for `to_copy` writable bytes and does not overlap `ctx.data`.
        unsafe {
            core::ptr::copy_nonoverlapping(
                ctx.data[ctx.pos..].as_ptr(),
                buffer.cast::<u8>(),
                to_copy,
            );
        }
        ctx.pos += to_copy;
        to_copy as i64
    }

    struct PortBuffers {
        channels: Vec<Vec<f32>>,
        ptrs: Vec<*mut f32>,
    }

    impl PortBuffers {
        fn new(channel_count: usize, max_frames: usize) -> Self {
            let channels = (0..channel_count)
                .map(|_| vec![0.0; max_frames])
                .collect();
            let ptrs = vec![core::ptr::null_mut(); channel_count];
            Self { channels, ptrs }
        }

        fn prepare_ptrs(&mut self, frames: usize, zero_fill: bool) -> *mut *mut f32 {
            for ch in 0..self.channels.len() {
                if zero_fill {
                    self.channels[ch][..frames].fill(0.0);
                }
                self.ptrs[ch] = self.channels[ch].as_mut_ptr();
            }
            if self.ptrs.is_empty() {
                core::ptr::null_mut()
            } else {
                self.ptrs.as_mut_ptr()
            }
        }
    }

    const MAX_PORTS_PER_DIRECTION: u32 = 64;
    const MAX_CHANNELS_PER_PORT: u32 = 64;
    const MAX_PARAMS: u32 = 4096;
    const MAX_FRAMES: u32 = 65_536;
    const MAX_PLANAR_SAMPLES: u64 = 4_194_304;
    type ParamMetadata = (Vec<ParamInfo>, HashMap<u32, *mut c_void>);

    /// Loaded and managed CLAP plugin instance on Windows and Unix.
    ///
    /// Supports up to 64 ports per direction, 1–64 channels per port and 4096 parameters.
    /// These limits bound host metadata counts. Native code still runs in the host process.
    pub struct ClapPluginInstance {
        plugin: *const ClapPlugin,
        _host: Box<ClapHost>,
        identity: PluginIdentity,
        has_audio_ports_ext: bool,
        input_ports: Vec<AudioPortSummary>,
        output_ports: Vec<AudioPortSummary>,
        params: Vec<ParamInfo>,
        param_cookies: HashMap<u32, *mut c_void>,
        pending_events: Vec<ClapEvent>,
        last_output_events: Vec<ClapEvent>,
        activated: bool,
        processing: bool,
        sample_rate: f64,
        min_frames: usize,
        max_frames: usize,
        steady_time: i64,
        in_port_buffers: Vec<PortBuffers>,
        out_port_buffers: Vec<PortBuffers>,
        // Dropped last so `plugin.destroy` and `_host` finish before releasing the DLL handle.
        _library: LibraryGuard,
    }

    impl ClapPluginInstance {
        /// Loads a CLAP plugin shared library (`.clap`, `.so`, `.dll`, `.dylib`) from `path`,
        /// initializes it, and queries identity, ports, and params.
        pub fn load(path: &Path) -> Result<Self, DspError> {
            let (module_key, entry_ptr) = acquire_library(path)?;
            let library = LibraryGuard(module_key);
            Self::init_from_entry(library, entry_ptr, path)
        }

        fn init_from_entry(
            library: LibraryGuard,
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

            // Take ownership before fallible metadata discovery so Drop calls destroy on rejection.
            let mut instance = Self {
                plugin: plugin_ptr,
                _host: host,
                identity,
                has_audio_ports_ext: false,
                input_ports: Vec::new(),
                output_ports: Vec::new(),
                params: Vec::new(),
                param_cookies: HashMap::new(),
                pending_events: Vec::new(),
                last_output_events: Vec::new(),
                activated: false,
                processing: false,
                sample_rate: 0.0,
                min_frames: 0,
                max_frames: 0,
                steady_time: 0,
                in_port_buffers: Vec::new(),
                out_port_buffers: Vec::new(),
                _library: library,
            };
            (instance.has_audio_ports_ext, instance.input_ports, instance.output_ports) =
                Self::query_audio_ports(plugin_ptr)?;
            instance.try_rescan_params()?;
            Ok(instance)
        }

        unsafe fn get_extension_ptr<T>(&self, ext_id: &[u8]) -> Option<*const T> {
            // SAFETY: Caller upholds `get_extension_ptr` invariants for `self.plugin` and `ext_id`.
            unsafe { Self::get_extension_ptr_raw(self.plugin, ext_id) }
        }

        unsafe fn get_extension_ptr_raw<T>(
            plugin_ptr: *const ClapPlugin,
            ext_id: &[u8],
        ) -> Option<*const T> {
            // SAFETY: `plugin_ptr` is initialized and valid.
            let plugin_ref = unsafe { &*plugin_ptr };
            let get_ext = plugin_ref.get_extension?;
            // SAFETY: `ext_id` is NUL-terminated static bytes.
            let raw = unsafe { get_ext(plugin_ptr, ext_id.as_ptr().cast()) };
            if raw.is_null() {
                None
            } else {
                Some(raw.cast::<T>())
            }
        }

        fn query_audio_ports(
            plugin_ptr: *const ClapPlugin,
        ) -> Result<(bool, Vec<AudioPortSummary>, Vec<AudioPortSummary>), DspError> {
            // SAFETY: `CLAP_EXT_AUDIO_PORTS` is NUL-terminated.
            let Some(ext_ptr) = (unsafe {
                Self::get_extension_ptr_raw::<ClapPluginAudioPorts>(plugin_ptr, CLAP_EXT_AUDIO_PORTS)
            }) else {
                return Ok((false, Vec::new(), Vec::new()));
            };
            // SAFETY: Extension pointer for `clap.audio-ports` points to `ClapPluginAudioPorts`.
            let ext = unsafe { &*ext_ptr };
            let (Some(count_fn), Some(get_fn)) = (ext.count, ext.get) else {
                return Err(DspError::PluginError("incomplete CLAP audio port extension".into()));
            };

            let read_ports = |is_input: bool| -> Result<Vec<AudioPortSummary>, DspError> {
                // SAFETY: `plugin_ptr` is valid on main thread after `init`.
                let n = unsafe { count_fn(plugin_ptr, is_input) };
                if n > MAX_PORTS_PER_DIRECTION {
                    return Err(DspError::PluginError(format!("unsupported CLAP port count {n}")));
                }
                let mut ports = Vec::with_capacity(n as usize);
                for i in 0..n {
                    let mut info = ClapAudioPortInfo {
                        id: 0,
                        name: [0; CLAP_NAME_SIZE],
                        flags: 0,
                        channel_count: 0,
                        port_type: core::ptr::null(),
                        in_place_pair: CLAP_INVALID_ID,
                    };
                    // SAFETY: `info` is valid stack storage for `ClapAudioPortInfo`.
                    let ok = unsafe { get_fn(plugin_ptr, i, is_input, &mut info) };
                    if ok {
                        if !(1..=MAX_CHANNELS_PER_PORT).contains(&info.channel_count) {
                            return Err(DspError::PluginError(format!(
                                "unsupported CLAP channel count {}", info.channel_count
                            )));
                        }
                        // SAFETY: `info.port_type` is null or a valid C string literal.
                        let port_type = unsafe { read_cstr_opt(info.port_type) };
                        ports.push(AudioPortSummary {
                            id: info.id,
                            name: read_fixed_cstr(&info.name),
                            channel_count: info.channel_count,
                            is_main: (info.flags & CLAP_AUDIO_PORT_IS_MAIN) != 0,
                            flags: info.flags,
                            port_type,
                            in_place_pair: info.in_place_pair,
                        });
                    } else {
                        return Err(DspError::PluginError(format!("missing CLAP port metadata at {i}")));
                    }
                }
                Ok(ports)
            };

            Ok((true, read_ports(true)?, read_ports(false)?))
        }

        fn query_params(plugin_ptr: *const ClapPlugin) -> Result<ParamMetadata, DspError> {
            let mut params = Vec::new();
            let mut cookies = HashMap::new();
            // SAFETY: `CLAP_EXT_PARAMS` is NUL-terminated.
            let Some(ext_ptr) = (unsafe {
                Self::get_extension_ptr_raw::<ClapPluginParams>(plugin_ptr, CLAP_EXT_PARAMS)
            }) else {
                return Ok((params, cookies));
            };
            // SAFETY: Extension pointer for `clap.params` points to `ClapPluginParams`.
            let ext = unsafe { &*ext_ptr };
            let (Some(count_fn), Some(get_info_fn)) = (ext.count, ext.get_info) else {
                return Err(DspError::PluginError("incomplete CLAP parameter extension".into()));
            };
            // SAFETY: `plugin_ptr` is initialized and called on main thread.
            let count = unsafe { count_fn(plugin_ptr) };
            if count > MAX_PARAMS {
                return Err(DspError::PluginError(format!(
                    "unsupported CLAP parameter count {count}"
                )));
            }
            params.reserve(count as usize);
            for idx in 0..count {
                let mut raw = ClapParamInfo {
                    id: CLAP_INVALID_ID,
                    flags: 0,
                    cookie: core::ptr::null_mut(),
                    name: [0; CLAP_NAME_SIZE],
                    module: [0; CLAP_PATH_SIZE],
                    min_value: 0.0,
                    max_value: 0.0,
                    default_value: 0.0,
                };
                // SAFETY: `raw` is valid stack storage for `ClapParamInfo`.
                if unsafe { get_info_fn(plugin_ptr, idx, &mut raw) } {
                    cookies.insert(raw.id, raw.cookie);
                    params.push(ParamInfo {
                        id: raw.id,
                        flags: raw.flags,
                        name: read_fixed_cstr(&raw.name),
                        module: read_fixed_cstr(&raw.module),
                        min_value: raw.min_value,
                        max_value: raw.max_value,
                        default_value: raw.default_value,
                    });
                } else {
                    return Err(DspError::PluginError(format!("missing CLAP parameter metadata at {idx}")));
                }
            }
            Ok((params, cookies))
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

        /// Returns all parameters exposed via `clap.params`.
        pub fn params(&self) -> &[ParamInfo] {
            &self.params
        }

        /// Refreshes metadata, clearing it on rejection. Use `try_rescan_params` for diagnostics.
        pub fn rescan_params(&mut self) {
            let _ = self.try_rescan_params();
        }

        /// Invalidates old cookies before rescanning and publishes only a complete result.
        pub fn try_rescan_params(&mut self) -> Result<(), DspError> {
            self.params.clear();
            self.param_cookies.clear();
            (self.params, self.param_cookies) = Self::query_params(self.plugin)?;
            Ok(())
        }

        /// Reads the current plain value of `param_id` via `clap.params.get_value`.
        pub fn get_param_value(&self, param_id: u32) -> Result<f64, DspError> {
            // SAFETY: `self.plugin` is initialized and valid on the main thread.
            let ext_ptr = unsafe {
                self.get_extension_ptr::<ClapPluginParams>(CLAP_EXT_PARAMS)
            }
            .ok_or_else(|| DspError::PluginError("plugin does not implement clap.params".into()))?;
            // SAFETY: `ext_ptr` points to valid `ClapPluginParams`.
            let ext = unsafe { &*ext_ptr };
            let get_value = ext.get_value.ok_or_else(|| {
                DspError::PluginError("clap.params.get_value is null".into())
            })?;
            let mut out = 0.0f64;
            // SAFETY: `out` is valid writable storage for a single `f64`.
            let ok = unsafe { get_value(self.plugin, param_id, &mut out) };
            if !ok {
                return Err(DspError::PluginError(format!(
                    "clap.params.get_value failed for param_id={param_id}"
                )));
            }
            Ok(out)
        }

        /// Formats a parameter value to text via `clap.params.value_to_text`.
        pub fn param_value_to_text(&self, param_id: u32, value: f64) -> Result<String, DspError> {
            // SAFETY: `self.plugin` is initialized and valid on the main thread.
            let ext_ptr = unsafe {
                self.get_extension_ptr::<ClapPluginParams>(CLAP_EXT_PARAMS)
            }
            .ok_or_else(|| DspError::PluginError("plugin does not implement clap.params".into()))?;
            // SAFETY: `ext_ptr` points to valid `ClapPluginParams`.
            let ext = unsafe { &*ext_ptr };
            let v2t = ext.value_to_text.ok_or_else(|| {
                DspError::PluginError("clap.params.value_to_text is null".into())
            })?;
            let mut buf = [0u8; CLAP_NAME_SIZE];
            // SAFETY: `buf` is valid writable memory of `CLAP_NAME_SIZE` bytes.
            let ok = unsafe {
                v2t(
                    self.plugin,
                    param_id,
                    value,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                )
            };
            if !ok {
                return Err(DspError::PluginError(format!(
                    "clap.params.value_to_text failed for param_id={param_id}"
                )));
            }
            Ok(read_fixed_cstr(&buf))
        }

        /// Parses display text into a plain parameter value via `clap.params.text_to_value`.
        pub fn param_text_to_value(&self, param_id: u32, text: &str) -> Result<f64, DspError> {
            // SAFETY: `self.plugin` is initialized and valid on the main thread.
            let ext_ptr = unsafe {
                self.get_extension_ptr::<ClapPluginParams>(CLAP_EXT_PARAMS)
            }
            .ok_or_else(|| DspError::PluginError("plugin does not implement clap.params".into()))?;
            // SAFETY: `ext_ptr` points to valid `ClapPluginParams`.
            let ext = unsafe { &*ext_ptr };
            let t2v = ext.text_to_value.ok_or_else(|| {
                DspError::PluginError("clap.params.text_to_value is null".into())
            })?;
            let c_text = CString::new(text).map_err(|_| {
                DspError::InvalidConfig("parameter text contains interior NUL".into())
            })?;
            let mut out = 0.0f64;
            // SAFETY: `c_text` is NUL-terminated and `out` is valid writable storage.
            let ok = unsafe { t2v(self.plugin, param_id, c_text.as_ptr(), &mut out) };
            if !ok {
                return Err(DspError::PluginError(format!(
                    "clap.params.text_to_value failed for param_id={param_id}"
                )));
            }
            Ok(out)
        }

        /// Queues a `ClapEvent` to be delivered in the next `process_block` / `flush_params` call.
        pub fn queue_event(&mut self, event: ClapEvent) {
            self.pending_events.push(event);
        }

        /// Queues a global `CLAP_EVENT_PARAM_VALUE` change at sample offset 0 for `param_id`.
        pub fn set_param_value(&mut self, param_id: u32, value: f64) -> Result<(), DspError> {
            if !value.is_finite() {
                return Err(DspError::InvalidConfig(
                    "parameter value must be finite".into(),
                ));
            }
            if !self.params.iter().any(|p| p.id == param_id) {
                return Err(DspError::InvalidConfig(format!(
                    "unknown parameter id {param_id}"
                )));
            }
            self.pending_events.push(ClapEvent::ParamValue {
                time: 0,
                param_id,
                value,
                note_id: -1,
                port_index: -1,
                channel: -1,
                key: -1,
                flags: CLAP_EVENT_IS_LIVE,
            });
            Ok(())
        }

        /// Flushes queued parameter events when not actively processing audio (`clap.params.flush`).
        pub fn flush_params(&mut self) -> Result<Vec<ClapEvent>, DspError> {
            if self.processing {
                return Err(DspError::PluginError(
                    "cannot flush parameters while processing; call process_block".into(),
                ));
            }
            // SAFETY: `self.plugin` is initialized and valid.
            let ext_ptr = unsafe {
                self.get_extension_ptr::<ClapPluginParams>(CLAP_EXT_PARAMS)
            }
            .ok_or_else(|| DspError::PluginError("plugin does not implement clap.params".into()))?;
            // SAFETY: `ext_ptr` points to valid `ClapPluginParams`.
            let ext = unsafe { &*ext_ptr };
            let flush_fn = ext.flush.ok_or_else(|| {
                DspError::PluginError("clap.params.flush is null".into())
            })?;

            let mut queued = core::mem::take(&mut self.pending_events);
            queued.sort_by_key(ClapEvent::time);
            let mut in_ctx = InputEventsCtx {
                events: queued
                    .iter()
                    .map(|ev| encode_raw_event(ev, &self.param_cookies))
                    .collect(),
            };
            let mut out_ctx = OutputEventsCtx { events: Vec::new() };
            let in_events = ClapInputEvents {
                ctx: (&raw mut in_ctx).cast(),
                size: Some(in_events_size),
                get: Some(in_events_get),
            };
            let out_events = ClapOutputEvents {
                ctx: (&raw mut out_ctx).cast(),
                try_push: Some(out_events_try_push),
            };

            // SAFETY: Plugin is not concurrently in `process`; event lists remain valid for `flush_fn`.
            unsafe {
                flush_fn(self.plugin, &in_events, &out_events);
            }
            self.last_output_events = out_ctx.events.clone();
            Ok(out_ctx.events)
        }

        /// Returns output events captured during the most recent `process_block` or `flush_params`.
        pub fn last_output_events(&self) -> &[ClapEvent] {
            &self.last_output_events
        }

        /// Returns `true` if the plugin exposes the `clap.state` extension.
        pub fn supports_state(&self) -> bool {
            // SAFETY: `self.plugin` is initialized and valid.
            unsafe { self.get_extension_ptr::<ClapPluginState>(CLAP_EXT_STATE) }.is_some()
        }

        /// Serializes plugin state into a byte vector via `clap.state.save`.
        pub fn save_state(&self) -> Result<Vec<u8>, DspError> {
            // SAFETY: `self.plugin` is initialized and valid on the main thread.
            let ext_ptr = unsafe { self.get_extension_ptr::<ClapPluginState>(CLAP_EXT_STATE) }
                .ok_or_else(|| {
                    DspError::PluginError("plugin does not implement clap.state".into())
                })?;
            // SAFETY: `ext_ptr` points to valid `ClapPluginState`.
            let ext = unsafe { &*ext_ptr };
            let save_fn = ext.save.ok_or_else(|| {
                DspError::PluginError("clap.state.save is null".into())
            })?;
            let mut ctx = OStreamCtx { data: Vec::new() };
            let ostream = ClapOStream {
                ctx: (&raw mut ctx).cast(),
                write: Some(ostream_write),
            };
            // SAFETY: `ostream` and `ctx` remain valid for the duration of `save_fn`.
            let ok = unsafe { save_fn(self.plugin, &ostream) };
            if !ok {
                return Err(DspError::PluginError(format!(
                    "clap.state.save failed for '{}'",
                    self.identity.id
                )));
            }
            Ok(ctx.data)
        }

        /// Restores plugin state from `data` via `clap.state.load` and refreshes parameter metadata.
        pub fn load_state(&mut self, data: &[u8]) -> Result<(), DspError> {
            // SAFETY: `self.plugin` is initialized and valid on the main thread.
            let ext_ptr = unsafe { self.get_extension_ptr::<ClapPluginState>(CLAP_EXT_STATE) }
                .ok_or_else(|| {
                    DspError::PluginError("plugin does not implement clap.state".into())
                })?;
            // SAFETY: `ext_ptr` points to valid `ClapPluginState`.
            let ext = unsafe { &*ext_ptr };
            let load_fn = ext.load.ok_or_else(|| {
                DspError::PluginError("clap.state.load is null".into())
            })?;
            let mut ctx = IStreamCtx { data, pos: 0 };
            let istream = ClapIStream {
                ctx: (&raw mut ctx).cast(),
                read: Some(istream_read),
            };
            // SAFETY: `istream` and `ctx` remain valid for the duration of `load_fn`.
            let ok = unsafe { load_fn(self.plugin, &istream) };
            if !ok {
                return Err(DspError::PluginError(format!(
                    "clap.state.load failed for '{}'",
                    self.identity.id
                )));
            }
            self.try_rescan_params()
        }

        /// Activates the plugin for processing with the specified sample rate and frame bounds.
        /// Supports at most 65,536 frames and 16 MiB of combined planar f32 sample storage.
        pub fn activate(
            &mut self,
            sample_rate: f64,
            min_frames: u32,
            max_frames: u32,
        ) -> Result<(), DspError> {
            if !sample_rate.is_finite()
                || sample_rate <= 0.0
                || min_frames == 0
                || max_frames > MAX_FRAMES
                || min_frames > max_frames
            {
                return Err(DspError::InvalidConfig(
                    "invalid plugin activation sample_rate or frame bounds".into(),
                ));
            }
            let channels: u64 = if self.has_audio_ports_ext {
                self.input_ports.iter().chain(&self.output_ports)
                    .map(|port| u64::from(port.channel_count)).sum()
            } else {
                4 // stereo input and output
            };
            if channels * u64::from(max_frames) > MAX_PLANAR_SAMPLES {
                return Err(DspError::InvalidConfig("CLAP planar buffer budget exceeded".into()));
            }
            if self.activated {
                self.deactivate();
            }

            let in_counts: Vec<usize> = if self.has_audio_ports_ext {
                self.input_ports
                    .iter()
                    .map(|p| p.channel_count as usize)
                    .collect()
            } else {
                vec![2]
            };
            let out_counts: Vec<usize> = if self.has_audio_ports_ext {
                self.output_ports
                    .iter()
                    .map(|p| p.channel_count as usize)
                    .collect()
            } else {
                vec![2]
            };

            self.in_port_buffers = in_counts
                .into_iter()
                .map(|ch| PortBuffers::new(ch, max_frames as usize))
                .collect();
            self.out_port_buffers = out_counts
                .into_iter()
                .map(|ch| PortBuffers::new(ch, max_frames as usize))
                .collect();
            self.sample_rate = sample_rate;
            self.min_frames = min_frames as usize;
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

        /// Processes an interleaved `Block` through the plugin using planar CLAP buffers and queued events.
        pub fn process_block(&mut self, block: &mut Block) -> Result<(), DspError> {
            self.process_block_with_events(block, &[]).map(|_| ())
        }

        /// Processes an interleaved `Block` with additional sample-accurate input events, returning output events.
        /// Invalid queued batches are discarded. On failure, the block stays dry and no
        /// output events are published. Native plugin state cannot be rolled back.
        pub fn process_block_with_events(
            &mut self,
            block: &mut Block,
            events: &[ClapEvent],
        ) -> Result<Vec<ClapEvent>, DspError> {
            self.last_output_events.clear();
            if !self.activated {
                return Err(DspError::PluginError("plugin is not activated".into()));
            }
            let frames = block.frames();
            let channels = block.channels();
            if !(self.min_frames..=self.max_frames).contains(&frames)
                || f64::from(block.sample_rate()) != self.sample_rate
            {
                return Err(DspError::BlockMismatch(format!(
                    "{frames} frames at {} Hz outside activated {}..={} frames at {} Hz",
                    block.sample_rate(), self.min_frames, self.max_frames, self.sample_rate
                )));
            }
            if let Some(main_in) = self.in_port_buffers.first()
                && channels != main_in.channels.len() {
                    return Err(DspError::BlockMismatch(format!(
                        "block channels ({channels}) do not match plugin main input port ({})",
                        main_in.channels.len()
                    )));
                }
            let main_out_ch = self
                .out_port_buffers
                .first()
                .map(|p| p.channels.len())
                .ok_or_else(|| {
                    DspError::PluginError("plugin has no audio output port".into())
                })?;
            if channels != main_out_ch {
                return Err(DspError::BlockMismatch(format!(
                    "block channels ({channels}) do not match plugin main output port ({main_out_ch})"
                )));
            }

            let invalid = |event: &ClapEvent| {
                event.time() as usize >= frames || match event {
                    ClapEvent::ParamValue { value, .. } => !value.is_finite(),
                    ClapEvent::ParamMod { amount, .. } => !amount.is_finite(),
                    ClapEvent::NoteOn { velocity, .. } | ClapEvent::NoteOff { velocity, .. } => !velocity.is_finite(),
                    _ => false,
                }
            };
            if self.pending_events.iter().any(invalid) {
                self.pending_events.clear();
                return Err(DspError::InvalidConfig("invalid queued CLAP event batch".into()));
            }
            if events.iter().any(invalid) {
                return Err(DspError::InvalidConfig("invalid CLAP event for block".into()));
            }
            if !self.processing {
                self.start_processing()?;
            }
            let samples = block.samples();
            let mut audio_inputs = Vec::with_capacity(self.in_port_buffers.len());
            for (port_idx, port) in self.in_port_buffers.iter_mut().enumerate() {
                let port_ch = port.channels.len();
                if port_idx == 0 {
                    for ch in 0..port_ch {
                        let dst = &mut port.channels[ch][..frames];
                        for f in 0..frames {
                            dst[f] = samples[f * channels + ch];
                        }
                    }
                }
                let data32 = port.prepare_ptrs(frames, port_idx != 0);
                audio_inputs.push(ClapAudioBuffer {
                    data32,
                    data64: core::ptr::null_mut(),
                    channel_count: port_ch as u32,
                    latency: 0,
                    constant_mask: 0,
                });
            }

            let mut audio_outputs = Vec::with_capacity(self.out_port_buffers.len());
            for port in &mut self.out_port_buffers {
                let port_ch = port.channels.len();
                let data32 = port.prepare_ptrs(frames, true);
                audio_outputs.push(ClapAudioBuffer {
                    data32,
                    data64: core::ptr::null_mut(),
                    channel_count: port_ch as u32,
                    latency: 0,
                    constant_mask: 0,
                });
            }

            let mut all_events = core::mem::take(&mut self.pending_events);
            all_events.extend_from_slice(events);
            all_events.sort_by_key(ClapEvent::time);

            let mut in_ctx = InputEventsCtx {
                events: all_events
                    .iter()
                    .map(|ev| encode_raw_event(ev, &self.param_cookies))
                    .collect(),
            };
            let mut out_ctx = OutputEventsCtx { events: Vec::new() };
            let in_events = ClapInputEvents {
                ctx: (&raw mut in_ctx).cast(),
                size: Some(in_events_size),
                get: Some(in_events_get),
            };
            let out_events = ClapOutputEvents {
                ctx: (&raw mut out_ctx).cast(),
                try_push: Some(out_events_try_push),
            };

            let process_ctx = ClapProcess {
                steady_time: self.steady_time,
                frames_count: frames as u32,
                transport: core::ptr::null(),
                audio_inputs: if audio_inputs.is_empty() {
                    core::ptr::null()
                } else {
                    audio_inputs.as_ptr()
                },
                audio_outputs: if audio_outputs.is_empty() {
                    core::ptr::null_mut()
                } else {
                    audio_outputs.as_mut_ptr()
                },
                audio_inputs_count: audio_inputs.len() as u32,
                audio_outputs_count: audio_outputs.len() as u32,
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

            if !(CLAP_PROCESS_CONTINUE..=CLAP_PROCESS_SLEEP).contains(&status) {
                return Err(DspError::PluginError(format!(
                    "unexpected process status {status} for '{}'", self.identity.id
                )));
            }
            let out_port = &self.out_port_buffers[0];
            if out_port.channels.iter().any(|ch| ch[..frames].iter().any(|x| !x.is_finite())) {
                return Err(DspError::PluginError(format!(
                    "non-finite audio from '{}'", self.identity.id
                )));
            }
            self.steady_time = self.steady_time.saturating_add(frames as i64);
            let out_samples = block.samples_mut();
            for f in 0..frames {
                for ch in 0..channels {
                    out_samples[f * channels + ch] = out_port.channels[ch][f];
                }
            }
            self.last_output_events = out_ctx.events.clone();
            Ok(out_ctx.events)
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
            // `_host` drops next, followed by `_library` (`LibraryGuard`), which releases the `DynLib` refcount.
        }
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::*;

    /// Stub for unsupported targets returning a clear unsupported error.
    pub struct ClapPluginInstance;

    impl ClapPluginInstance {
        pub fn load(_path: &Path) -> Result<Self, DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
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

        pub fn params(&self) -> &[ParamInfo] {
            unreachable!()
        }

        pub fn rescan_params(&mut self) {}

        pub fn try_rescan_params(&mut self) -> Result<(), DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn get_param_value(&self, _param_id: u32) -> Result<f64, DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn param_value_to_text(&self, _param_id: u32, _value: f64) -> Result<String, DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn param_text_to_value(&self, _param_id: u32, _text: &str) -> Result<f64, DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn queue_event(&mut self, _event: ClapEvent) {}

        pub fn set_param_value(&mut self, _param_id: u32, _value: f64) -> Result<(), DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn flush_params(&mut self) -> Result<Vec<ClapEvent>, DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn last_output_events(&self) -> &[ClapEvent] {
            &[]
        }

        pub fn supports_state(&self) -> bool {
            false
        }

        pub fn save_state(&self) -> Result<Vec<u8>, DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn load_state(&mut self, _data: &[u8]) -> Result<(), DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn activate(
            &mut self,
            _sample_rate: f64,
            _min_frames: u32,
            _max_frames: u32,
        ) -> Result<(), DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn start_processing(&mut self) -> Result<(), DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn stop_processing(&mut self) {}

        pub fn deactivate(&mut self) {}

        pub fn process_block(&mut self, _block: &mut Block) -> Result<(), DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }

        pub fn process_block_with_events(
            &mut self,
            _block: &mut Block,
            _events: &[ClapEvent],
        ) -> Result<Vec<ClapEvent>, DspError> {
            Err(DspError::PluginError(
                "CLAP host requires Windows or Unix".into(),
            ))
        }
    }
}

pub use imp::ClapPluginInstance;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("{prefix}_{}_{n}", std::process::id()));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn linux_clap_search_paths_follow_spec_order_and_deduplicate() {
        let mut env = HashMap::new();
        env.insert(
            "CLAP_PATH",
            OsString::from("/opt/custom/clap::relative/clap:/usr/lib/clap:/srv/clap"),
        );
        env.insert("HOME", OsString::from("/home/tester"));

        let paths = clap_search_paths_with_env(|k| env.get(k).cloned());
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/opt/custom/clap"),
                PathBuf::from("/usr/lib/clap"),
                PathBuf::from("/srv/clap"),
                PathBuf::from("/home/tester/.clap"),
            ]
        );

        let no_env = clap_search_paths_with_env(|_| None);
        assert_eq!(no_env, vec![PathBuf::from("/usr/lib/clap")]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_clap_search_paths_follow_spec_order() {
        let mut env = HashMap::new();
        env.insert("CLAP_PATH", OsString::from(r"C:\Custom\CLAP;D:\More\CLAP"));
        env.insert("COMMONPROGRAMFILES", OsString::from(r"C:\Program Files\Common Files"));
        env.insert("LOCALAPPDATA", OsString::from(r"C:\Users\Tester\AppData\Local"));

        let paths = clap_search_paths_with_env(|k| env.get(k).cloned());
        assert_eq!(
            paths,
            vec![
                PathBuf::from(r"C:\Custom\CLAP"),
                PathBuf::from(r"D:\More\CLAP"),
                PathBuf::from(r"C:\Program Files\Common Files\CLAP"),
                PathBuf::from(r"C:\Users\Tester\AppData\Local\Programs\Common\CLAP"),
            ]
        );
    }

    #[test]
    fn resolve_plugin_by_name_rejects_invalid_names() {
        for bad in ["", "../escape", "sub/plugin", r"sub\plugin", "nul\0byte"] {
            let err = resolve_plugin_by_name_in(bad, None, &[])
                .expect_err("invalid plugin name must fail");
            assert!(matches!(err, DspError::PluginError(_)), "bad={bad:?}");
        }
    }

    #[test]
    fn discover_and_resolve_from_clap_search_dirs_and_examples() {
        let root = TempDir::new("audio_dsp_clap_search");
        let target_dir = root.path.join("target");
        let examples_dir = target_dir.join("debug").join("examples");
        let clap_dir_a = root.path.join("clap_a");
        let clap_nested = clap_dir_a.join("vendor").join("sub");
        let clap_dir_b = root.path.join("clap_b");
        std::fs::create_dir_all(&examples_dir).unwrap();
        std::fs::create_dir_all(&clap_nested).unwrap();
        std::fs::create_dir_all(&clap_dir_b).unwrap();

        let example_file = examples_dir.join(format!(
            "{}example_fx{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        ));
        std::fs::write(&example_file, b"dummy").unwrap();

        let nested_clap = clap_nested.join("nested_synth.clap");
        let second_clap = clap_dir_b.join("second_fx.clap");
        let decoy_txt = clap_dir_a.join("readme.txt");
        let decoy_so = clap_dir_a.join("ignored.so");
        std::fs::write(&nested_clap, b"dummy").unwrap();
        std::fs::write(&second_clap, b"dummy").unwrap();
        std::fs::write(&decoy_txt, b"dummy").unwrap();
        std::fs::write(&decoy_so, b"dummy").unwrap();

        #[cfg(unix)]
        {
            // Verify recursive discovery terminates cleanly on symlink loops.
            let loop_link = clap_nested.join("loop_back");
            std::os::unix::fs::symlink(&clap_dir_a, &loop_link).unwrap();
        }

        let search_dirs = vec![clap_dir_a.clone(), clap_dir_b.clone()];
        let (discovered, scanned_dirs) = discover_clap_plugins_with_stats(&search_dirs);
        assert_eq!(
            scanned_dirs, 4,
            "recursive discovery must visit each real directory once even with symlink cycles"
        );
        assert_eq!(
            discovered,
            vec![
                absolutize_as_found(&nested_clap),
                absolutize_as_found(&second_clap),
            ]
        );

        let resolved_example =
            resolve_plugin_by_name_in("example_fx", Some(&target_dir), &search_dirs).unwrap();
        assert_eq!(resolved_example, absolutize_as_found(&example_file));

        let resolved_nested =
            resolve_plugin_by_name_in("nested_synth", Some(&target_dir), &search_dirs).unwrap();
        assert_eq!(resolved_nested, absolutize_as_found(&nested_clap));

        let resolved_without_target =
            resolve_plugin_by_name_in("second_fx", None, &search_dirs).unwrap();
        assert_eq!(resolved_without_target, absolutize_as_found(&second_clap));

        assert!(resolve_plugin_by_name_in("ignored", None, &search_dirs).is_err());
    }

    #[test]
    fn windows_verbatim_prefix_is_stripped() {
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\C:\Program Files\Common Files\CLAP\foo.clap")
                .as_deref(),
            Some(r"C:\Program Files\Common Files\CLAP\foo.clap")
        );
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\UNC\server\share\plugins\foo.clap").as_deref(),
            Some(r"\\server\share\plugins\foo.clap")
        );
        assert_eq!(strip_windows_verbatim_str(r"C:\plain\foo.clap"), None);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_symlinked_clap_by_link_name_and_deduplicate_by_realpath() {
        let root = TempDir::new("audio_dsp_clap_symlink_name");
        let opt_dir = root.path.join("opt").join("foo");
        let clap_dir_a = root.path.join("clap_a");
        let clap_dir_b = root.path.join("clap_b");
        std::fs::create_dir_all(&opt_dir).unwrap();
        std::fs::create_dir_all(&clap_dir_a).unwrap();
        std::fs::create_dir_all(&clap_dir_b).unwrap();

        let real_target = opt_dir.join("foo-1.2.clap");
        std::fs::write(&real_target, b"dummy").unwrap();

        let alias_link = clap_dir_a.join("foo.clap");
        std::os::unix::fs::symlink(&real_target, &alias_link).unwrap();

        let dup_link = clap_dir_b.join("foo-dup.clap");
        std::os::unix::fs::symlink(&real_target, &dup_link).unwrap();

        let expected_link = std::path::absolute(&alias_link).unwrap();

        // Resolving by symlink name must find the symlink path, not fail on the target's name.
        let resolved = resolve_plugin_by_name_in("foo", None, std::slice::from_ref(&clap_dir_a))
            .expect("symlinked .clap must resolve by its link name");
        assert_eq!(resolved, expected_link);

        // Target's underlying name is not exposed under clap_dir_a when only the differently named link exists.
        assert!(
            resolve_plugin_by_name_in("foo-1.2", None, std::slice::from_ref(&clap_dir_a)).is_err()
        );

        // Separate realpath deduplication drops later aliases/real copies pointing to the same target.
        let discovered = discover_clap_plugins_in(&[clap_dir_a, clap_dir_b, opt_dir]);
        assert_eq!(discovered, vec![expected_link]);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_symlinked_clap_aliases_both_directions_without_duplicates() {
        let root = TempDir::new("audio_dsp_clap_symlink_both_directions");
        let opt_dir = root.path.join("opt").join("foo");
        let clap_dir_a = root.path.join("clap_a");
        let clap_dir_b = root.path.join("clap_b");
        std::fs::create_dir_all(&opt_dir).unwrap();
        std::fs::create_dir_all(&clap_dir_a).unwrap();
        std::fs::create_dir_all(&clap_dir_b).unwrap();

        let real_target = opt_dir.join("foo-1.2.clap");
        std::fs::write(&real_target, b"dummy").unwrap();

        let alias_link = clap_dir_a.join("foo.clap");
        std::os::unix::fs::symlink(&real_target, &alias_link).unwrap();

        let dup_link = clap_dir_b.join("foo-dup.clap");
        std::os::unix::fs::symlink(&real_target, &dup_link).unwrap();

        let expected_link = std::path::absolute(&alias_link).unwrap();
        let expected_dup = std::path::absolute(&dup_link).unwrap();
        let expected_target = std::path::absolute(&real_target).unwrap();

        // Direction 1: symlink appears before duplicate symlink and real target.
        let link_first = vec![clap_dir_a.clone(), clap_dir_b.clone(), opt_dir.clone()];
        assert_eq!(
            discover_clap_plugins_in(&link_first),
            vec![expected_link.clone()],
            "discovery must still deduplicate aliases pointing to the same target"
        );
        assert_eq!(
            resolve_plugin_by_name_in("foo", None, &link_first)
                .expect("link name must resolve when link is first"),
            expected_link
        );
        assert_eq!(
            resolve_plugin_by_name_in("foo-dup", None, &link_first)
                .expect("secondary alias must resolve even when deduplicated from discovery"),
            expected_dup
        );
        assert_eq!(
            resolve_plugin_by_name_in("foo-1.2", None, &link_first)
                .expect("target name must resolve even when an earlier symlink points to it"),
            expected_target
        );

        // Direction 2: real target appears before symlinks.
        let target_first = vec![opt_dir, clap_dir_a, clap_dir_b];
        assert_eq!(
            discover_clap_plugins_in(&target_first),
            vec![expected_target.clone()],
            "discovery must still deduplicate when real target is found first"
        );
        assert_eq!(
            resolve_plugin_by_name_in("foo-1.2", None, &target_first)
                .expect("target name must resolve when target is first"),
            expected_target
        );
        assert_eq!(
            resolve_plugin_by_name_in("foo", None, &target_first)
                .expect("link name must resolve even when its real target appears earlier"),
            expected_link
        );
        assert_eq!(
            resolve_plugin_by_name_in("foo-dup", None, &target_first)
                .expect("secondary alias must resolve when its real target appears earlier"),
            expected_dup
        );
    }
}
