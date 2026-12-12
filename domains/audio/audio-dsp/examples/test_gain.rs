use audio_dsp::plugin::{
    CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_INVALID_ID, CLAP_PLUGIN_FACTORY_ID,
    CLAP_PORT_STEREO, CLAP_PROCESS_CONTINUE, CLAP_PROCESS_ERROR, CLAP_VERSION_INIT,
    ClapAudioPortInfo, ClapHost, ClapPlugin, ClapPluginAudioPorts, ClapPluginDescriptor,
    ClapPluginEntry, ClapPluginFactory, ClapProcess,
};
use core::ffi::{CStr, c_char, c_void};

const PLUGIN_ID: &CStr = c"audio-dsp-test-gain";
const PLUGIN_NAME: &CStr = c"Test Gain";
const PLUGIN_VENDOR: &CStr = c"Broadsword";
const PLUGIN_URL: &CStr = c"https://broadsword.local";
const PLUGIN_VERSION: &CStr = c"0.1.0";
const PLUGIN_DESC: &CStr = c"0.5x stereo gain test CLAP plugin";
const FEATURE_AUDIO_EFFECT: &CStr = c"audio-effect";
const FEATURE_STEREO: &CStr = c"stereo";

struct FeatureList([*const c_char; 3]);
// SAFETY: Feature pointers refer to immutable static C-string literals.
unsafe impl Sync for FeatureList {}

static FEATURES: FeatureList = FeatureList([
    FEATURE_AUDIO_EFFECT.as_ptr(),
    FEATURE_STEREO.as_ptr(),
    core::ptr::null(),
]);

static DESCRIPTOR: ClapPluginDescriptor = ClapPluginDescriptor {
    clap_version: CLAP_VERSION_INIT,
    id: PLUGIN_ID.as_ptr(),
    name: PLUGIN_NAME.as_ptr(),
    vendor: PLUGIN_VENDOR.as_ptr(),
    url: PLUGIN_URL.as_ptr(),
    manual_url: core::ptr::null(),
    support_url: core::ptr::null(),
    version: PLUGIN_VERSION.as_ptr(),
    description: PLUGIN_DESC.as_ptr(),
    features: FEATURES.0.as_ptr(),
};

unsafe extern "C" fn audio_ports_count(_plugin: *const ClapPlugin, _is_input: bool) -> u32 {
    1
}

unsafe extern "C" fn audio_ports_get(
    _plugin: *const ClapPlugin,
    index: u32,
    is_input: bool,
    info: *mut ClapAudioPortInfo,
) -> bool {
    if index != 0 || info.is_null() {
        return false;
    }
    let port_name: &[u8] = if is_input {
        b"Stereo In\0"
    } else {
        b"Stereo Out\0"
    };
    let mut name_buf = [0u8; 256];
    name_buf[..port_name.len()].copy_from_slice(port_name);
    // SAFETY: Caller provides a valid writable `ClapAudioPortInfo`.
    unsafe {
        *info = ClapAudioPortInfo {
            id: if is_input { 0 } else { 1 },
            name: name_buf,
            flags: CLAP_AUDIO_PORT_IS_MAIN,
            channel_count: 2,
            port_type: CLAP_PORT_STEREO.as_ptr().cast(),
            in_place_pair: CLAP_INVALID_ID,
        };
    }
    true
}

static AUDIO_PORTS_EXT: ClapPluginAudioPorts = ClapPluginAudioPorts {
    count: Some(audio_ports_count),
    get: Some(audio_ports_get),
};

unsafe extern "C" fn plugin_init(_plugin: *const ClapPlugin) -> bool {
    true
}

unsafe extern "C" fn plugin_destroy(plugin: *const ClapPlugin) {
    if !plugin.is_null() {
        // SAFETY: `plugin` was allocated via `Box::into_raw` in `factory_create_plugin`.
        let _ = unsafe { Box::from_raw(plugin.cast_mut()) };
    }
}

unsafe extern "C" fn plugin_activate(
    _plugin: *const ClapPlugin,
    _sample_rate: f64,
    _min_frames: u32,
    _max_frames: u32,
) -> bool {
    true
}

unsafe extern "C" fn plugin_deactivate(_plugin: *const ClapPlugin) {}

unsafe extern "C" fn plugin_start_processing(_plugin: *const ClapPlugin) -> bool {
    true
}

unsafe extern "C" fn plugin_stop_processing(_plugin: *const ClapPlugin) {}

unsafe extern "C" fn plugin_reset(_plugin: *const ClapPlugin) {}

unsafe extern "C" fn plugin_process(
    _plugin: *const ClapPlugin,
    process: *const ClapProcess,
) -> i32 {
    if process.is_null() {
        return CLAP_PROCESS_ERROR;
    }
    // SAFETY: Host guarantees `process` and its audio buffer arrays are valid for `frames_count`.
    let p = unsafe { &*process };
    if p.audio_inputs_count == 0
        || p.audio_outputs_count == 0
        || p.audio_inputs.is_null()
        || p.audio_outputs.is_null()
    {
        return CLAP_PROCESS_ERROR;
    }
    // SAFETY: Counts >= 1 were checked above.
    let in_buf = unsafe { &*p.audio_inputs };
    // SAFETY: Counts >= 1 were checked above.
    let out_buf = unsafe { &*p.audio_outputs };
    if in_buf.data32.is_null() || out_buf.data32.is_null() {
        return CLAP_PROCESS_ERROR;
    }
    let channels = in_buf.channel_count.min(out_buf.channel_count) as usize;
    let frames = p.frames_count as usize;
    for ch in 0..channels {
        // SAFETY: Host provides `channel_count` channel pointers in `data32`.
        let in_ch_ptr = unsafe { *in_buf.data32.add(ch) };
        // SAFETY: Host provides `channel_count` channel pointers in `data32`.
        let out_ch_ptr = unsafe { *out_buf.data32.add(ch) };
        if in_ch_ptr.is_null() || out_ch_ptr.is_null() {
            return CLAP_PROCESS_ERROR;
        }
        // SAFETY: Each channel buffer has `frames` readable/writable `f32` samples.
        let in_slice = unsafe { core::slice::from_raw_parts(in_ch_ptr, frames) };
        // SAFETY: Output buffer does not alias mutable input or other channels.
        let out_slice = unsafe { core::slice::from_raw_parts_mut(out_ch_ptr, frames) };
        for (dst, &src) in out_slice.iter_mut().zip(in_slice.iter()) {
            *dst = src * 0.5;
        }
    }
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn plugin_get_extension(
    _plugin: *const ClapPlugin,
    id: *const c_char,
) -> *const c_void {
    if id.is_null() {
        return core::ptr::null();
    }
    // SAFETY: Host passes a valid NUL-terminated extension identifier string.
    let id_bytes = unsafe { CStr::from_ptr(id) }.to_bytes_with_nul();
    if id_bytes == CLAP_EXT_AUDIO_PORTS {
        (&raw const AUDIO_PORTS_EXT).cast()
    } else {
        core::ptr::null()
    }
}

unsafe extern "C" fn plugin_on_main_thread(_plugin: *const ClapPlugin) {}

unsafe extern "C" fn factory_get_plugin_count(_factory: *const ClapPluginFactory) -> u32 {
    1
}

unsafe extern "C" fn factory_get_plugin_descriptor(
    _factory: *const ClapPluginFactory,
    index: u32,
) -> *const ClapPluginDescriptor {
    if index == 0 {
        &raw const DESCRIPTOR
    } else {
        core::ptr::null()
    }
}

unsafe extern "C" fn factory_create_plugin(
    _factory: *const ClapPluginFactory,
    host: *const ClapHost,
    plugin_id: *const c_char,
) -> *const ClapPlugin {
    if host.is_null() || plugin_id.is_null() {
        return core::ptr::null();
    }
    // SAFETY: Host passes a valid NUL-terminated plugin identifier string.
    let id_cstr = unsafe { CStr::from_ptr(plugin_id) };
    if id_cstr != PLUGIN_ID {
        return core::ptr::null();
    }
    let plugin = Box::new(ClapPlugin {
        desc: &raw const DESCRIPTOR,
        plugin_data: core::ptr::null_mut(),
        init: Some(plugin_init),
        destroy: Some(plugin_destroy),
        activate: Some(plugin_activate),
        deactivate: Some(plugin_deactivate),
        start_processing: Some(plugin_start_processing),
        stop_processing: Some(plugin_stop_processing),
        reset: Some(plugin_reset),
        process: Some(plugin_process),
        get_extension: Some(plugin_get_extension),
        on_main_thread: Some(plugin_on_main_thread),
    });
    Box::into_raw(plugin)
}

static FACTORY: ClapPluginFactory = ClapPluginFactory {
    get_plugin_count: Some(factory_get_plugin_count),
    get_plugin_descriptor: Some(factory_get_plugin_descriptor),
    create_plugin: Some(factory_create_plugin),
};

unsafe extern "C" fn entry_init(_plugin_path: *const c_char) -> bool {
    true
}

unsafe extern "C" fn entry_deinit() {}

unsafe extern "C" fn entry_get_factory(factory_id: *const c_char) -> *const c_void {
    if factory_id.is_null() {
        return core::ptr::null();
    }
    // SAFETY: Host passes a valid NUL-terminated factory identifier string.
    let id_bytes = unsafe { CStr::from_ptr(factory_id) }.to_bytes_with_nul();
    if id_bytes == CLAP_PLUGIN_FACTORY_ID {
        (&raw const FACTORY).cast()
    } else {
        core::ptr::null()
    }
}

#[unsafe(no_mangle)]
pub static clap_entry: ClapPluginEntry = ClapPluginEntry {
    clap_version: CLAP_VERSION_INIT,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(entry_get_factory),
};
