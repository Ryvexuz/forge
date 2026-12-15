use audio_dsp::block::{Block, XorShift64};
use audio_dsp::plugin::{
    CLAP_EVENT_IS_LIVE, CLAP_PARAM_IS_AUTOMATABLE, ClapAudioBuffer, ClapAudioPortInfo, ClapEvent,
    ClapEventHeader, ClapEventMidi, ClapEventNote, ClapEventParamGesture, ClapEventParamMod,
    ClapEventParamValue, ClapHost, ClapHostAudioPorts, ClapHostParams, ClapHostState, ClapIStream,
    ClapInputEvents, ClapOStream, ClapOutputEvents, ClapParamInfo, ClapPlugin,
    ClapPluginAudioPorts, ClapPluginDescriptor, ClapPluginEntry, ClapPluginFactory,
    ClapPluginInstance, ClapPluginParams, ClapPluginState, ClapProcess, ClapVersion,
    clap_search_paths, discover_clap_plugins_in, resolve_clap_include_dir, resolve_plugin_by_name,
};
use audio_dsp::processor::DspError;
use core::mem::{offset_of, size_of};
use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("{prefix}_{pid}_{seq}"));
        fs::create_dir(&path).expect("reserve fresh temp dir for CLAP C test");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

enum CCompiler {
    #[cfg(windows)]
    Clang(PathBuf),
    #[cfg(windows)]
    MsvcCl(PathBuf),
    #[cfg(not(windows))]
    Cc(PathBuf),
}

#[cfg(windows)]
fn find_vswhere_cl() -> Option<PathBuf> {
    let pf86 = std::env::var_os("ProgramFiles(x86)")?;
    let vswhere = PathBuf::from(pf86)
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe");
    if !vswhere.is_file() {
        return None;
    }
    let output = Command::new(&vswhere)
        .args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let install_path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if install_path.is_empty() {
        return None;
    }
    let msvc_root = PathBuf::from(install_path)
        .join("VC")
        .join("Tools")
        .join("MSVC");
    let mut versions: Vec<PathBuf> = fs::read_dir(&msvc_root)
        .ok()?
        .filter_map(|e| e.ok().map(|de| de.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    let latest = versions.pop()?;
    let cl = latest.join("bin").join("Hostx64").join("x64").join("cl.exe");
    cl.is_file().then_some(cl)
}

#[cfg(not(windows))]
fn find_in_path(program: &str) -> Option<PathBuf> {
    let candidate = Path::new(program);
    if candidate.components().count() > 1 {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let full = dir.join(program);
        if full.is_file() {
            return Some(full);
        }
    }
    None
}

fn resolve_c_compiler() -> CCompiler {
    #[cfg(windows)]
    {
        if let Ok(lldb_dap_dir) =
            resolve_from_manifest_or_cwd(NativeLib::LldbDap, Some(env!("CARGO_MANIFEST_DIR")))
        {
            let clang = lldb_dap_dir.join("bin").join("clang.exe");
            if clang.is_file() {
                return CCompiler::Clang(clang);
            }
        }
        if let Some(cl) = find_vswhere_cl() {
            return CCompiler::MsvcCl(cl);
        }
        panic!(
            "No C compiler found: staged NativeLib::LldbDap clang.exe missing and vswhere cl.exe fallback unavailable"
        );
    }

    #[cfg(not(windows))]
    {
        if let Some(cc_env) = std::env::var("CC").ok().filter(|v| !v.trim().is_empty())
            && let Some(resolved) = find_in_path(cc_env.trim())
        {
            return CCompiler::Cc(resolved);
        }
        for name in ["cc", "gcc", "clang"] {
            if let Some(resolved) = find_in_path(name) {
                return CCompiler::Cc(resolved);
            }
        }
        panic!("No C compiler found in PATH (tried CC, cc, gcc, clang)");
    }
}

fn compile_c_shared_library(
    compiler: &CCompiler,
    clap_include_dir: &Path,
    source_path: &Path,
    output_lib: &Path,
) {
    let mut cmd = match compiler {
        #[cfg(windows)]
        CCompiler::Clang(clang) => {
            let mut c = Command::new(clang);
            c.arg("-shared")
                .arg("-std=c11")
                .arg("-O2")
                .arg("-Wall")
                .arg("-Wextra")
                .arg("-I")
                .arg(clap_include_dir)
                .arg("-o")
                .arg(output_lib)
                .arg(source_path);
            c
        }
        #[cfg(windows)]
        CCompiler::MsvcCl(cl) => {
            let mut c = Command::new(cl);
            c.arg("/nologo")
                .arg("/LD")
                .arg("/O2")
                .arg("/I")
                .arg(clap_include_dir)
                .arg(source_path)
                .arg(format!("/Fe:{}", output_lib.display()));
            c
        }
        #[cfg(not(windows))]
        CCompiler::Cc(cc) => {
            let mut c = Command::new(cc);
            c.arg("-fPIC")
                .arg("-shared")
                .arg("-std=c11")
                .arg("-O2")
                .arg("-Wall")
                .arg("-Wextra")
                .arg("-Werror")
                .arg("-I")
                .arg(clap_include_dir)
                .arg("-o")
                .arg(output_lib)
                .arg(source_path);
            c
        }
    };
    let output = cmd.output().expect("invoke C compiler");
    assert!(
        output.status.success(),
        "C compiler failed ({}):\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output_lib.is_file(),
        "expected compiled plugin library at {}",
        output_lib.display()
    );
}

fn resolve_example_binary(name: &str) -> PathBuf {
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            for ancestor in exe.ancestors().skip(1) {
                if let Some(dir_name) = ancestor.file_name().and_then(|n| n.to_str())
                    && (dir_name == "debug" || dir_name == "release")
                {
                    return ancestor.parent().map(Path::to_path_buf);
                }
            }
            None
        })
        .expect("locate Cargo target directory for example binary");
    let filename = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let primary = target_dir.join(profile).join("examples").join(&filename);
    if primary.is_file() {
        return primary;
    }
    let debug_fallback = target_dir.join("debug").join("examples").join(&filename);
    if debug_fallback.is_file() {
        return debug_fallback;
    }
    panic!(
        "missing example binary `{name}` at {} (run `cargo test -p audio-dsp` to build examples)",
        primary.display()
    );
}

#[test]
fn plugin_loads_and_reports_identity() {
    let path = resolve_plugin_by_name("test_gain")
        .expect("CARGO_TARGET_DIR must be set and test_gain cdylib must exist");
    let plugin = ClapPluginInstance::load(&path).expect("load test_gain plugin");

    let id = plugin.identity();
    assert_eq!(id.id, "audio-dsp-test-gain");
    assert_eq!(id.name, "Test Gain");
    assert_eq!(id.version, "0.1.0");
    assert!(id.clap_version.major >= 1);

    assert_eq!(plugin.input_ports().len(), 1);
    assert_eq!(plugin.input_ports()[0].channel_count, 2);
    assert_eq!(plugin.output_ports().len(), 1);
    assert_eq!(plugin.output_ports()[0].channel_count, 2);

    let missing = resolve_plugin_by_name("no_such_plugin_a27")
        .expect_err("missing plugin name must fail");
    assert!(matches!(missing, DspError::PluginError(_)));
}

#[test]
fn plugin_enforces_negotiated_block_before_processing() {
    let path = resolve_plugin_by_name("test_gain").unwrap();
    let mut plugin = ClapPluginInstance::load(&path).unwrap();
    let mut valid = Block::from_interleaved(64, 2, 48_000, vec![0.75; 128]).unwrap();
    assert!(matches!(plugin.process_block(&mut valid), Err(DspError::PluginError(_))));
    assert!(matches!(plugin.activate(48_000.0, 0, 64), Err(DspError::InvalidConfig(_))));
    plugin.activate(48_000.0, 32, 64).unwrap();
    for (frames, channels, rate) in [(31, 2, 48_000), (65, 2, 48_000), (64, 1, 48_000), (64, 2, 44_100)] {
        let mut bad = Block::new(frames, channels, rate).unwrap();
        bad.samples_mut().fill(0.25);
        let dry = bad.clone();
        assert!(matches!(plugin.process_block(&mut bad), Err(DspError::BlockMismatch(_))));
        assert_eq!(bad, dry);
    }
    plugin.process_block(&mut valid).unwrap();
    assert_eq!(valid.samples(), &[0.375; 128]);
}

#[test]
fn plugin_gain_halves_signal() {
    const FRAMES: usize = 512;
    const CHANNELS: usize = 2;
    const SAMPLE_RATE: u32 = 48_000;

    let path = resolve_plugin_by_name("test_gain")
        .expect("CARGO_TARGET_DIR must be set and test_gain cdylib must exist");
    let mut plugin = ClapPluginInstance::load(&path).expect("load test_gain plugin");

    plugin
        .activate(f64::from(SAMPLE_RATE), FRAMES as u32, FRAMES as u32)
        .expect("activate plugin");
    plugin.start_processing().expect("start processing");

    let mut rng = XorShift64::new(0x0A11_0A21_2026_0001);
    let mut input = Vec::with_capacity(FRAMES * CHANNELS);
    for _ in 0..(FRAMES * CHANNELS) {
        input.push(rng.next_f32_nonzero());
    }

    let mut block =
        Block::from_interleaved(FRAMES, CHANNELS, SAMPLE_RATE, input.clone()).expect("block");
    plugin.process_block(&mut block).expect("process block");

    for (i, (&src, &dst)) in input.iter().zip(block.samples().iter()).enumerate() {
        let expected = src * 0.5;
        assert_eq!(
            dst.to_bits(),
            expected.to_bits(),
            "sample {i}: dst={dst} != expected={expected}"
        );
    }
}

#[test]
fn clap_headers_resolve_via_native_locator_and_match_1_2_x() {
    let clap_dir = resolve_from_manifest_or_cwd(
        NativeLib::Clap,
        Some(env!("CARGO_MANIFEST_DIR")),
    )
    .expect("NativeLib::Clap must resolve from forge.toml, FORGE_NATIVE_ROOT, or FORGE_CLAP_DIR");
    assert!(
        clap_dir.is_dir(),
        "resolved CLAP directory does not exist: {}",
        clap_dir.display()
    );

    let include_dir = resolve_clap_include_dir().expect("resolve_clap_include_dir");
    assert_eq!(include_dir, clap_dir.join("include"));

    let clap_h = include_dir.join("clap").join("clap.h");
    assert!(clap_h.is_file(), "missing {}", clap_h.display());

    let version_h_path = include_dir.join("clap").join("version.h");
    let version_h = fs::read_to_string(&version_h_path).expect("read clap/version.h");
    assert!(
        version_h.contains("#define CLAP_VERSION_MAJOR 1"),
        "expected CLAP_VERSION_MAJOR 1 in {}",
        version_h_path.display()
    );
    assert!(
        version_h.contains("#define CLAP_VERSION_MINOR 2"),
        "expected CLAP_VERSION_MINOR 2 in {}",
        version_h_path.display()
    );
    assert!(
        version_h.contains("#define CLAP_VERSION_REVISION "),
        "expected CLAP_VERSION_REVISION in {}",
        version_h_path.display()
    );
}

#[test]
fn clap_rust_abi_matches_c_header_layout_exactly() {
    let include_dir = resolve_clap_include_dir().expect("resolve CLAP include dir");
    let compiler = resolve_c_compiler();
    let temp = TempDirGuard::new("audio_dsp_clap_abi");

    let c_src = temp.path().join("abi_check.c");
    let exe_path = temp
        .path()
        .join(format!("abi_check{}", std::env::consts::EXE_SUFFIX));
    let c_code = r#"
#include <clap/clap.h>
#include <stddef.h>
#include <stdio.h>

#define EMIT_SIZE(T) printf("SIZE %s %zu\n", #T, sizeof(T))
#define EMIT_OFF(T, F) printf("OFF %s.%s %zu\n", #T, #F, offsetof(T, F))

int main(void) {
    printf("VER %u %u %u\n", CLAP_VERSION_MAJOR, CLAP_VERSION_MINOR, CLAP_VERSION_REVISION);
    EMIT_SIZE(clap_version_t);
    EMIT_SIZE(clap_plugin_entry_t);
    EMIT_OFF(clap_plugin_entry_t, get_factory);
    EMIT_SIZE(clap_plugin_descriptor_t);
    EMIT_OFF(clap_plugin_descriptor_t, features);
    EMIT_SIZE(clap_host_t);
    EMIT_OFF(clap_host_t, request_callback);
    EMIT_SIZE(clap_plugin_t);
    EMIT_OFF(clap_plugin_t, process);
    EMIT_OFF(clap_plugin_t, on_main_thread);
    EMIT_SIZE(clap_plugin_factory_t);
    EMIT_OFF(clap_plugin_factory_t, create_plugin);
    EMIT_SIZE(clap_audio_port_info_t);
    EMIT_OFF(clap_audio_port_info_t, channel_count);
    EMIT_OFF(clap_audio_port_info_t, in_place_pair);
    EMIT_SIZE(clap_plugin_audio_ports_t);
    EMIT_SIZE(clap_host_audio_ports_t);
    EMIT_SIZE(clap_param_info_t);
    EMIT_OFF(clap_param_info_t, cookie);
    EMIT_OFF(clap_param_info_t, name);
    EMIT_OFF(clap_param_info_t, module);
    EMIT_OFF(clap_param_info_t, min_value);
    EMIT_OFF(clap_param_info_t, default_value);
    EMIT_SIZE(clap_plugin_params_t);
    EMIT_OFF(clap_plugin_params_t, flush);
    EMIT_SIZE(clap_host_params_t);
    EMIT_SIZE(clap_istream_t);
    EMIT_SIZE(clap_ostream_t);
    EMIT_SIZE(clap_plugin_state_t);
    EMIT_SIZE(clap_host_state_t);
    EMIT_SIZE(clap_audio_buffer_t);
    EMIT_OFF(clap_audio_buffer_t, constant_mask);
    EMIT_SIZE(clap_event_header_t);
    EMIT_SIZE(clap_event_note_t);
    EMIT_OFF(clap_event_note_t, velocity);
    EMIT_SIZE(clap_event_param_value_t);
    EMIT_OFF(clap_event_param_value_t, cookie);
    EMIT_OFF(clap_event_param_value_t, value);
    EMIT_SIZE(clap_event_param_mod_t);
    EMIT_OFF(clap_event_param_mod_t, amount);
    EMIT_SIZE(clap_event_param_gesture_t);
    EMIT_SIZE(clap_event_midi_t);
    EMIT_SIZE(clap_input_events_t);
    EMIT_SIZE(clap_output_events_t);
    EMIT_SIZE(clap_process_t);
    EMIT_OFF(clap_process_t, audio_outputs);
    EMIT_OFF(clap_process_t, out_events);
    return 0;
}
"#;
    fs::write(&c_src, c_code).expect("write abi_check.c");

    let compile_out = match &compiler {
        #[cfg(windows)]
        CCompiler::Clang(clang) => Command::new(clang)
            .arg("-std=c11")
            .arg("-I")
            .arg(&include_dir)
            .arg("-o")
            .arg(&exe_path)
            .arg(&c_src)
            .output()
            .expect("run clang for abi_check"),
        #[cfg(windows)]
        CCompiler::MsvcCl(cl) => Command::new(cl)
            .arg("/nologo")
            .arg("/I")
            .arg(&include_dir)
            .arg(&c_src)
            .arg(format!("/Fe:{}", exe_path.display()))
            .output()
            .expect("run cl.exe for abi_check"),
        #[cfg(not(windows))]
        CCompiler::Cc(cc) => Command::new(cc)
            .arg("-std=c11")
            .arg("-Wall")
            .arg("-Wextra")
            .arg("-Werror")
            .arg("-I")
            .arg(&include_dir)
            .arg("-o")
            .arg(&exe_path)
            .arg(&c_src)
            .output()
            .expect("run cc for abi_check"),
    };
    assert!(
        compile_out.status.success(),
        "abi_check compile failed: {}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let run_out = Command::new(&exe_path)
        .output()
        .expect("execute abi_check probe");
    assert!(run_out.status.success(), "abi_check probe failed");
    let stdout = String::from_utf8_lossy(&run_out.stdout);

    let expected = [
        (
            "VER",
            format!(
                "{} {} {}",
                audio_dsp::plugin::CLAP_VERSION_MAJOR,
                audio_dsp::plugin::CLAP_VERSION_MINOR,
                audio_dsp::plugin::CLAP_VERSION_REVISION
            ),
        ),
        ("SIZE clap_version_t", size_of::<ClapVersion>().to_string()),
        (
            "SIZE clap_plugin_entry_t",
            size_of::<ClapPluginEntry>().to_string(),
        ),
        (
            "OFF clap_plugin_entry_t.get_factory",
            offset_of!(ClapPluginEntry, get_factory).to_string(),
        ),
        (
            "SIZE clap_plugin_descriptor_t",
            size_of::<ClapPluginDescriptor>().to_string(),
        ),
        (
            "OFF clap_plugin_descriptor_t.features",
            offset_of!(ClapPluginDescriptor, features).to_string(),
        ),
        ("SIZE clap_host_t", size_of::<ClapHost>().to_string()),
        (
            "OFF clap_host_t.request_callback",
            offset_of!(ClapHost, request_callback).to_string(),
        ),
        ("SIZE clap_plugin_t", size_of::<ClapPlugin>().to_string()),
        (
            "OFF clap_plugin_t.process",
            offset_of!(ClapPlugin, process).to_string(),
        ),
        (
            "OFF clap_plugin_t.on_main_thread",
            offset_of!(ClapPlugin, on_main_thread).to_string(),
        ),
        (
            "SIZE clap_plugin_factory_t",
            size_of::<ClapPluginFactory>().to_string(),
        ),
        (
            "OFF clap_plugin_factory_t.create_plugin",
            offset_of!(ClapPluginFactory, create_plugin).to_string(),
        ),
        (
            "SIZE clap_audio_port_info_t",
            size_of::<ClapAudioPortInfo>().to_string(),
        ),
        (
            "OFF clap_audio_port_info_t.channel_count",
            offset_of!(ClapAudioPortInfo, channel_count).to_string(),
        ),
        (
            "OFF clap_audio_port_info_t.in_place_pair",
            offset_of!(ClapAudioPortInfo, in_place_pair).to_string(),
        ),
        (
            "SIZE clap_plugin_audio_ports_t",
            size_of::<ClapPluginAudioPorts>().to_string(),
        ),
        (
            "SIZE clap_host_audio_ports_t",
            size_of::<ClapHostAudioPorts>().to_string(),
        ),
        (
            "SIZE clap_param_info_t",
            size_of::<ClapParamInfo>().to_string(),
        ),
        (
            "OFF clap_param_info_t.cookie",
            offset_of!(ClapParamInfo, cookie).to_string(),
        ),
        (
            "OFF clap_param_info_t.name",
            offset_of!(ClapParamInfo, name).to_string(),
        ),
        (
            "OFF clap_param_info_t.module",
            offset_of!(ClapParamInfo, module).to_string(),
        ),
        (
            "OFF clap_param_info_t.min_value",
            offset_of!(ClapParamInfo, min_value).to_string(),
        ),
        (
            "OFF clap_param_info_t.default_value",
            offset_of!(ClapParamInfo, default_value).to_string(),
        ),
        (
            "SIZE clap_plugin_params_t",
            size_of::<ClapPluginParams>().to_string(),
        ),
        (
            "OFF clap_plugin_params_t.flush",
            offset_of!(ClapPluginParams, flush).to_string(),
        ),
        (
            "SIZE clap_host_params_t",
            size_of::<ClapHostParams>().to_string(),
        ),
        ("SIZE clap_istream_t", size_of::<ClapIStream>().to_string()),
        ("SIZE clap_ostream_t", size_of::<ClapOStream>().to_string()),
        (
            "SIZE clap_plugin_state_t",
            size_of::<ClapPluginState>().to_string(),
        ),
        (
            "SIZE clap_host_state_t",
            size_of::<ClapHostState>().to_string(),
        ),
        (
            "SIZE clap_audio_buffer_t",
            size_of::<ClapAudioBuffer>().to_string(),
        ),
        (
            "OFF clap_audio_buffer_t.constant_mask",
            offset_of!(ClapAudioBuffer, constant_mask).to_string(),
        ),
        (
            "SIZE clap_event_header_t",
            size_of::<ClapEventHeader>().to_string(),
        ),
        (
            "SIZE clap_event_note_t",
            size_of::<ClapEventNote>().to_string(),
        ),
        (
            "OFF clap_event_note_t.velocity",
            offset_of!(ClapEventNote, velocity).to_string(),
        ),
        (
            "SIZE clap_event_param_value_t",
            size_of::<ClapEventParamValue>().to_string(),
        ),
        (
            "OFF clap_event_param_value_t.cookie",
            offset_of!(ClapEventParamValue, cookie).to_string(),
        ),
        (
            "OFF clap_event_param_value_t.value",
            offset_of!(ClapEventParamValue, value).to_string(),
        ),
        (
            "SIZE clap_event_param_mod_t",
            size_of::<ClapEventParamMod>().to_string(),
        ),
        (
            "OFF clap_event_param_mod_t.amount",
            offset_of!(ClapEventParamMod, amount).to_string(),
        ),
        (
            "SIZE clap_event_param_gesture_t",
            size_of::<ClapEventParamGesture>().to_string(),
        ),
        (
            "SIZE clap_event_midi_t",
            size_of::<ClapEventMidi>().to_string(),
        ),
        (
            "SIZE clap_input_events_t",
            size_of::<ClapInputEvents>().to_string(),
        ),
        (
            "SIZE clap_output_events_t",
            size_of::<ClapOutputEvents>().to_string(),
        ),
        ("SIZE clap_process_t", size_of::<ClapProcess>().to_string()),
        (
            "OFF clap_process_t.audio_outputs",
            offset_of!(ClapProcess, audio_outputs).to_string(),
        ),
        (
            "OFF clap_process_t.out_events",
            offset_of!(ClapProcess, out_events).to_string(),
        ),
    ];

    for (key, rust_val) in expected {
        let prefix = format!("{key} ");
        let matched = stdout
            .lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("missing ABI line `{prefix}` in:\n{stdout}"));
        let c_val = matched[prefix.len()..].trim();
        assert_eq!(c_val, rust_val, "ABI mismatch for {key}");
    }
}

const C_GAIN_SOURCE: &str = r#"
#include <clap/clap.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum {
    PARAM_GAIN = 100,
    PARAM_BIAS = 200
};

typedef struct {
    const clap_host_t *host;
    double gain;
    double bias;
    double sample_rate;
    bool active;
    bool processing;
} c_gain_plugin_t;

typedef struct {
    uint32_t magic;
    double gain;
    double bias;
} c_gain_state_t;

static const uint32_t STATE_MAGIC = 0x43474E31u;

static const char *const FEATURES[] = {
    CLAP_PLUGIN_FEATURE_AUDIO_EFFECT,
    CLAP_PLUGIN_FEATURE_UTILITY,
    CLAP_PLUGIN_FEATURE_STEREO,
    NULL
};

static const clap_plugin_descriptor_t DESCRIPTOR = {
    .clap_version = CLAP_VERSION_INIT,
    .id = "broadsword.test.c-gain",
    .name = "Broadsword C Gain",
    .vendor = "Broadsword",
    .url = "https://broadsword.local/c-gain",
    .manual_url = "",
    .support_url = "",
    .version = "1.2.11",
    .description = "Real C CLAP plugin compiled against clap.h for host verification",
    .features = FEATURES
};

static uint32_t CLAP_ABI audio_ports_count(const clap_plugin_t *plugin, bool is_input) {
    (void)plugin;
    (void)is_input;
    return TEST_PORTS;
}

static bool CLAP_ABI audio_ports_get(
    const clap_plugin_t *plugin,
    uint32_t index,
    bool is_input,
    clap_audio_port_info_t *info
) {
    (void)plugin;
    if (index >= TEST_PORTS || !info) return false;
    // The two-port fixture deliberately omits its final descriptor.
    if (TEST_PORTS == 2 && index == 1) return false;
    memset(info, 0, sizeof(*info));
    info->id = 2 * index + (is_input ? 1 : 2);
    snprintf(info->name, sizeof(info->name), "%s", is_input ? "C Main In" : "C Main Out");
    info->flags = index == 0 ? CLAP_AUDIO_PORT_IS_MAIN : 0;
    info->channel_count = TEST_CHANNELS;
    info->port_type = TEST_CHANNELS == 2 ? CLAP_PORT_STEREO : NULL;
    info->in_place_pair = CLAP_INVALID_ID;
    return true;
}

static const clap_plugin_audio_ports_t AUDIO_PORTS_EXT = {
    .count = audio_ports_count,
    .get = audio_ports_get
};

static uint32_t CLAP_ABI params_count(const clap_plugin_t *plugin) {
    const c_gain_plugin_t *p = (const c_gain_plugin_t *)plugin->plugin_data;
    return TEST_PARAMS + (p->active && TEST_PARAMS == 4096);
}

static bool CLAP_ABI params_get_info(
    const clap_plugin_t *plugin,
    uint32_t param_index,
    clap_param_info_t *param_info
) {
    if (!plugin || !param_info) return false;
    c_gain_plugin_t *p = (c_gain_plugin_t *)plugin->plugin_data;
    memset(param_info, 0, sizeof(*param_info));
    if (param_index == 0) {
        param_info->id = PARAM_GAIN;
        param_info->flags = CLAP_PARAM_IS_AUTOMATABLE;
        param_info->cookie = &p->gain;
        snprintf(param_info->name, sizeof(param_info->name), "Gain");
        snprintf(param_info->module, sizeof(param_info->module), "Amp");
        param_info->min_value = 0.0;
        param_info->max_value = 4.0;
        param_info->default_value = 1.0;
        return true;
    } else if (param_index == 1) {
        param_info->id = PARAM_BIAS;
        param_info->flags = CLAP_PARAM_IS_AUTOMATABLE;
        param_info->cookie = &p->bias;
        snprintf(param_info->name, sizeof(param_info->name), "Bias");
        snprintf(param_info->module, sizeof(param_info->module), "Amp/DC");
        param_info->min_value = -1.0;
        param_info->max_value = 1.0;
        param_info->default_value = 0.0;
        return true;
    }
    // The three-parameter fixture deliberately omits its final descriptor.
    if (TEST_PARAMS != 3 && param_index < TEST_PARAMS) {
        param_info->id = 1000 + param_index;
        snprintf(param_info->name, sizeof(param_info->name), "Extra %u", param_index);
        param_info->max_value = 1.0;
        return true;
    }
    return false;
}

static bool CLAP_ABI params_get_value(
    const clap_plugin_t *plugin,
    clap_id param_id,
    double *out_value
) {
    if (!plugin || !out_value) return false;
    const c_gain_plugin_t *p = (const c_gain_plugin_t *)plugin->plugin_data;
    if (param_id == PARAM_GAIN) {
        *out_value = p->gain;
        return true;
    } else if (param_id == PARAM_BIAS) {
        *out_value = p->bias;
        return true;
    }
    return false;
}

static bool CLAP_ABI params_value_to_text(
    const clap_plugin_t *plugin,
    clap_id param_id,
    double value,
    char *out_buffer,
    uint32_t out_buffer_capacity
) {
    (void)plugin;
    if (!out_buffer || out_buffer_capacity == 0) return false;
    if (param_id == PARAM_GAIN || param_id == PARAM_BIAS) {
        snprintf(out_buffer, out_buffer_capacity, "%.3f", value);
        return true;
    }
    return false;
}

static bool CLAP_ABI params_text_to_value(
    const clap_plugin_t *plugin,
    clap_id param_id,
    const char *param_value_text,
    double *out_value
) {
    (void)plugin;
    if (!param_value_text || !out_value) return false;
    if (param_id != PARAM_GAIN && param_id != PARAM_BIAS) return false;
    char *end = NULL;
    double v = strtod(param_value_text, &end);
    if (end == param_value_text) return false;
    *out_value = v;
    return true;
}

static void apply_param_event(c_gain_plugin_t *p, const clap_event_header_t *hdr) {
    if (!hdr || hdr->space_id != CLAP_CORE_EVENT_SPACE_ID) return;
    if (hdr->type == CLAP_EVENT_PARAM_VALUE) {
        const clap_event_param_value_t *ev = (const clap_event_param_value_t *)hdr;
        if (ev->param_id == PARAM_GAIN) {
            if (ev->cookie && ev->cookie != &p->gain) return;
            p->gain = ev->value;
        } else if (ev->param_id == PARAM_BIAS) {
            if (ev->cookie && ev->cookie != &p->bias) return;
            p->bias = ev->value;
        }
    }
}

static void CLAP_ABI params_flush(
    const clap_plugin_t *plugin,
    const clap_input_events_t *in,
    const clap_output_events_t *out
) {
    (void)out;
    if (!plugin || !in) return;
    c_gain_plugin_t *p = (c_gain_plugin_t *)plugin->plugin_data;
    uint32_t n = in->size(in);
    for (uint32_t i = 0; i < n; ++i) {
        apply_param_event(p, in->get(in, i));
    }
}

static const clap_plugin_params_t PARAMS_EXT = {
    .count = params_count,
    .get_info = params_get_info,
    .get_value = params_get_value,
    .value_to_text = params_value_to_text,
    .text_to_value = params_text_to_value,
    .flush = params_flush
};

static bool CLAP_ABI state_save(const clap_plugin_t *plugin, const clap_ostream_t *stream) {
    if (!plugin || !stream || !stream->write) return false;
    const c_gain_plugin_t *p = (const c_gain_plugin_t *)plugin->plugin_data;
    c_gain_state_t st = {
        .magic = STATE_MAGIC,
        .gain = p->gain,
        .bias = p->bias
    };
    const uint8_t *bytes = (const uint8_t *)&st;
    size_t total = sizeof(st);
    size_t written = 0;
    while (written < total) {
        int64_t n = stream->write(stream, bytes + written, (uint64_t)(total - written));
        if (n <= 0) return false;
        written += (size_t)n;
    }
    return true;
}

static bool CLAP_ABI state_load(const clap_plugin_t *plugin, const clap_istream_t *stream) {
    if (!plugin || !stream || !stream->read) return false;
    c_gain_plugin_t *p = (c_gain_plugin_t *)plugin->plugin_data;
    c_gain_state_t st;
    memset(&st, 0, sizeof(st));
    uint8_t *bytes = (uint8_t *)&st;
    size_t total = sizeof(st);
    size_t read_bytes = 0;
    while (read_bytes < total) {
        int64_t n = stream->read(stream, bytes + read_bytes, (uint64_t)(total - read_bytes));
        if (n <= 0) return false;
        read_bytes += (size_t)n;
    }
    if (st.magic != STATE_MAGIC) return false;
    p->gain = st.gain;
    p->bias = st.bias;
    return true;
}

static const clap_plugin_state_t STATE_EXT = {
    .save = state_save,
    .load = state_load
};

static bool CLAP_ABI plugin_init(const clap_plugin_t *plugin) {
    c_gain_plugin_t *p = (c_gain_plugin_t *)plugin->plugin_data;
    if (p->host && p->host->get_extension) {
        (void)p->host->get_extension(p->host, CLAP_EXT_PARAMS);
        (void)p->host->get_extension(p->host, CLAP_EXT_STATE);
        (void)p->host->get_extension(p->host, CLAP_EXT_AUDIO_PORTS);
    }
    return true;
}

static void CLAP_ABI plugin_destroy(const clap_plugin_t *plugin) {
    if (!plugin) return;
    free(plugin->plugin_data);
    free((void *)plugin);
}

static bool CLAP_ABI plugin_activate(
    const clap_plugin_t *plugin,
    double sample_rate,
    uint32_t min_frames_count,
    uint32_t max_frames_count
) {
    (void)min_frames_count;
    (void)max_frames_count;
    c_gain_plugin_t *p = (c_gain_plugin_t *)plugin->plugin_data;
    p->sample_rate = sample_rate;
    p->active = true;
    return true;
}

static void CLAP_ABI plugin_deactivate(const clap_plugin_t *plugin) {
    c_gain_plugin_t *p = (c_gain_plugin_t *)plugin->plugin_data;
    p->active = false;
}

static bool CLAP_ABI plugin_start_processing(const clap_plugin_t *plugin) {
    c_gain_plugin_t *p = (c_gain_plugin_t *)plugin->plugin_data;
    p->processing = true;
    return true;
}

static void CLAP_ABI plugin_stop_processing(const clap_plugin_t *plugin) {
    c_gain_plugin_t *p = (c_gain_plugin_t *)plugin->plugin_data;
    p->processing = false;
}

static void CLAP_ABI plugin_reset(const clap_plugin_t *plugin) {
    (void)plugin;
}

static clap_process_status CLAP_ABI plugin_process(
    const clap_plugin_t *plugin,
    const clap_process_t *process
) {
    if (!plugin || !process) return CLAP_PROCESS_ERROR;
    if (process->audio_inputs_count < 1 || process->audio_outputs_count < 1) {
        return CLAP_PROCESS_ERROR;
    }
    c_gain_plugin_t *p = (c_gain_plugin_t *)plugin->plugin_data;
    const clap_audio_buffer_t *in_buf = &process->audio_inputs[0];
    clap_audio_buffer_t *out_buf = &process->audio_outputs[0];
    if (!in_buf->data32 || !out_buf->data32) return CLAP_PROCESS_ERROR;
    // Out-of-band input markers exercise failures after touching plugin output.
    float marker = in_buf->data32[0][0];
    if (marker == -9 || marker == -10 || marker == -11) {
        out_buf->data32[0][0] = NAN;
        if (marker == -9) return CLAP_PROCESS_ERROR;
        if (marker == -10) return 99;
        return CLAP_PROCESS_CONTINUE;
    }

    uint32_t channels = in_buf->channel_count < out_buf->channel_count
        ? in_buf->channel_count
        : out_buf->channel_count;
    uint32_t frames = process->frames_count;
    uint32_t ev_count = process->in_events ? process->in_events->size(process->in_events) : 0;
    uint32_t ev_idx = 0;

    for (uint32_t f = 0; f < frames; ++f) {
        while (ev_idx < ev_count) {
            const clap_event_header_t *hdr = process->in_events->get(process->in_events, ev_idx);
            if (!hdr || hdr->time > f) break;
            apply_param_event(p, hdr);
            if (hdr->type == CLAP_EVENT_PARAM_VALUE && process->out_events && process->out_events->try_push) {
                const clap_event_param_value_t *pev = (const clap_event_param_value_t *)hdr;
                clap_event_param_gesture_t ack = {
                    .header = {
                        .size = sizeof(clap_event_param_gesture_t),
                        .time = f,
                        .space_id = CLAP_CORE_EVENT_SPACE_ID,
                        .type = CLAP_EVENT_PARAM_GESTURE_END,
                        .flags = 0
                    },
                    .param_id = pev->param_id
                };
                process->out_events->try_push(process->out_events, &ack.header);
            }
            ev_idx++;
        }
        for (uint32_t ch = 0; ch < channels; ++ch) {
            float s = in_buf->data32[ch][f];
            out_buf->data32[ch][f] = (float)((double)s * p->gain + p->bias);
        }
    }
    while (ev_idx < ev_count) {
        apply_param_event(p, process->in_events->get(process->in_events, ev_idx));
        ev_idx++;
    }
    out_buf->constant_mask = 0;
    return CLAP_PROCESS_CONTINUE;
}

static const void *CLAP_ABI plugin_get_extension(const clap_plugin_t *plugin, const char *id) {
    (void)plugin;
    if (!id) return NULL;
    if (strcmp(id, CLAP_EXT_AUDIO_PORTS) == 0) return &AUDIO_PORTS_EXT;
    if (strcmp(id, CLAP_EXT_PARAMS) == 0) return &PARAMS_EXT;
    if (strcmp(id, CLAP_EXT_STATE) == 0) return &STATE_EXT;
    return NULL;
}

static void CLAP_ABI plugin_on_main_thread(const clap_plugin_t *plugin) {
    (void)plugin;
}

static uint32_t CLAP_ABI factory_get_plugin_count(const clap_plugin_factory_t *factory) {
    (void)factory;
    return 1;
}

static const clap_plugin_descriptor_t *CLAP_ABI factory_get_plugin_descriptor(
    const clap_plugin_factory_t *factory,
    uint32_t index
) {
    (void)factory;
    return index == 0 ? &DESCRIPTOR : NULL;
}

static const clap_plugin_t *CLAP_ABI factory_create_plugin(
    const clap_plugin_factory_t *factory,
    const clap_host_t *host,
    const char *plugin_id
) {
    (void)factory;
    if (!host || !plugin_id || strcmp(plugin_id, DESCRIPTOR.id) != 0) {
        return NULL;
    }
    c_gain_plugin_t *data = (c_gain_plugin_t *)calloc(1, sizeof(c_gain_plugin_t));
    clap_plugin_t *plug = (clap_plugin_t *)calloc(1, sizeof(clap_plugin_t));
    if (!data || !plug) {
        free(data);
        free(plug);
        return NULL;
    }
    data->host = host;
    data->gain = 1.0;
    data->bias = 0.0;

    plug->desc = &DESCRIPTOR;
    plug->plugin_data = data;
    plug->init = plugin_init;
    plug->destroy = plugin_destroy;
    plug->activate = plugin_activate;
    plug->deactivate = plugin_deactivate;
    plug->start_processing = plugin_start_processing;
    plug->stop_processing = plugin_stop_processing;
    plug->reset = plugin_reset;
    plug->process = plugin_process;
    plug->get_extension = plugin_get_extension;
    plug->on_main_thread = plugin_on_main_thread;
    return plug;
}

static const clap_plugin_factory_t FACTORY = {
    .get_plugin_count = factory_get_plugin_count,
    .get_plugin_descriptor = factory_get_plugin_descriptor,
    .create_plugin = factory_create_plugin
};

static bool CLAP_ABI entry_init(const char *plugin_path) {
    (void)plugin_path;
    return true;
}

static void CLAP_ABI entry_deinit(void) {}

static const void *CLAP_ABI entry_get_factory(const char *factory_id) {
    if (factory_id && strcmp(factory_id, CLAP_PLUGIN_FACTORY_ID) == 0) {
        return &FACTORY;
    }
    return NULL;
}

CLAP_EXPORT const clap_plugin_entry_t clap_entry = {
    .clap_version = CLAP_VERSION_INIT,
    .init = entry_init,
    .deinit = entry_deinit,
    .get_factory = entry_get_factory
};
"#;
fn compile_gain(temp: &TempDirGuard, ports: u32, channels: u32, params: u32) -> PathBuf {
    let include_dir = resolve_clap_include_dir().expect("resolve CLAP include dir");
    let compiler = resolve_c_compiler();
    let c_src = temp.path().join("c_gain_plugin.c");
    let dll_path = temp.path().join("c_gain_plugin.clap");
    let defines = format!(
        "#define TEST_PORTS {ports}\n#define TEST_CHANNELS {channels}\n#define TEST_PARAMS {params}\n"
    );
    fs::write(&c_src, defines + C_GAIN_SOURCE).expect("write c_gain_plugin.c");
    compile_c_shared_library(&compiler, &include_dir, &c_src, &dll_path);
    dll_path
}

#[test]
fn plugin_activation_frame_limit_preserves_previous_activation() {
    let path = resolve_plugin_by_name("test_gain").unwrap();
    let mut plugin = ClapPluginInstance::load(&path).unwrap();
    plugin.activate(48_000.0, 1, 65_536).unwrap();
    assert!(matches!(
        plugin.activate(48_000.0, 1, 65_537),
        Err(DspError::InvalidConfig(_))
    ));
    let mut block = Block::new(65_536, 2, 48_000).unwrap();
    block.samples_mut().fill(0.125);
    plugin.process_block(&mut block).unwrap();
    assert!(block.samples().iter().all(|&value| value == 0.0625));
}

#[test]
fn c_plugin_metadata_limits_and_combined_buffer_budget() {
    for (ports, channels, params, reason) in [
        (65, 2, 2, "port count"),
        (1, 65, 2, "channel count"),
        (1, 0, 2, "channel count"),
        (1, 2, 4097, "parameter count"),
        (2, 2, 2, "port metadata"),
        (1, 2, 3, "parameter metadata"),
    ] {
        let temp = TempDirGuard::new("audio_dsp_c_limits");
        let path = compile_gain(&temp, ports, channels, params);
        assert!(matches!(
            ClapPluginInstance::load(&path),
            Err(DspError::PluginError(msg)) if msg.contains(reason)
        ), "{reason}");
    }
    let temp = TempDirGuard::new("audio_dsp_c_limits");
    let path = compile_gain(&temp, 64, 64, 4096);
    let mut plugin = ClapPluginInstance::load(&path).unwrap();
    assert_eq!(plugin.input_ports().len(), 64);
    assert_eq!(plugin.output_ports().len(), 64);
    assert_eq!(plugin.params().len(), 4096);
    // 2 directions * 64 ports * 64 channels * 512 frames * sizeof(f32) = 16 MiB.
    plugin.activate(48_000.0, 1, 512).unwrap();
    assert!(matches!(
        plugin.activate(48_000.0, 1, 513),
        Err(DspError::InvalidConfig(msg)) if msg.contains("buffer budget")
    ));
    // This fixture advertises one extra parameter while activated.
    assert!(matches!(
        plugin.try_rescan_params(),
        Err(DspError::PluginError(msg)) if msg.contains("parameter count")
    ));
    assert!(plugin.params().is_empty());
    assert!(plugin.set_param_value(100, 0.75).is_err());
    plugin.deactivate();
    plugin.rescan_params();
    assert_eq!(plugin.params().len(), 4096);
    plugin.set_param_value(100, 0.75).unwrap();
    plugin.flush_params().unwrap();
    assert_eq!(plugin.get_param_value(100).unwrap(), 0.75);
}

#[test]
fn real_c_clap_plugin_full_host_roundtrip() {
    let temp = TempDirGuard::new("audio_dsp_c_clap");
    let dll_path = compile_gain(&temp, 1, 2, 2);

    let mut plugin = ClapPluginInstance::load(&dll_path).expect("load C .clap plugin DLL");

    // 1. Verify descriptor & CLAP 1.2.x version
    let id = plugin.identity();
    assert_eq!(id.id, "broadsword.test.c-gain");
    assert_eq!(id.name, "Broadsword C Gain");
    assert_eq!(id.vendor, "Broadsword");
    assert_eq!(id.version, "1.2.11");
    assert_eq!(id.clap_version.major, 1);
    assert_eq!(id.clap_version.minor, 2);

    // 2. Verify clap.audio-ports
    assert_eq!(plugin.input_ports().len(), 1);
    assert_eq!(plugin.input_ports()[0].id, 1);
    assert_eq!(plugin.input_ports()[0].name, "C Main In");
    assert_eq!(plugin.input_ports()[0].channel_count, 2);
    assert!(plugin.input_ports()[0].is_main);
    assert_eq!(plugin.input_ports()[0].port_type, "stereo");

    assert_eq!(plugin.output_ports().len(), 1);
    assert_eq!(plugin.output_ports()[0].id, 2);
    assert_eq!(plugin.output_ports()[0].name, "C Main Out");
    assert_eq!(plugin.output_ports()[0].channel_count, 2);
    assert!(plugin.output_ports()[0].is_main);
    assert_eq!(plugin.output_ports()[0].port_type, "stereo");

    // 3. Verify clap.params metadata & values
    assert_eq!(plugin.params().len(), 2);
    assert_eq!(plugin.params()[0].id, 100);
    assert_eq!(plugin.params()[0].name, "Gain");
    assert_eq!(plugin.params()[0].module, "Amp");
    assert_eq!(plugin.params()[0].flags, CLAP_PARAM_IS_AUTOMATABLE);
    assert_eq!(plugin.params()[0].min_value, 0.0);
    assert_eq!(plugin.params()[0].max_value, 4.0);
    assert_eq!(plugin.params()[0].default_value, 1.0);

    assert_eq!(plugin.params()[1].id, 200);
    assert_eq!(plugin.params()[1].name, "Bias");
    assert_eq!(plugin.params()[1].module, "Amp/DC");
    assert_eq!(plugin.params()[1].min_value, -1.0);
    assert_eq!(plugin.params()[1].max_value, 1.0);
    assert_eq!(plugin.params()[1].default_value, 0.0);

    assert_eq!(plugin.get_param_value(100).unwrap(), 1.0);
    assert_eq!(plugin.get_param_value(200).unwrap(), 0.0);
    assert_eq!(plugin.param_value_to_text(100, 2.25).unwrap(), "2.250");
    assert!((plugin.param_text_to_value(100, "1.75").unwrap() - 1.75).abs() < 1e-12);

    // 4. Activate & process with CLAP_EVENT_PARAM_VALUE (both queued and sample-accurate)
    const FRAMES: usize = 64;
    const CHANNELS: usize = 2;
    const SAMPLE_RATE: u32 = 48_000;

    plugin
        .activate(f64::from(SAMPLE_RATE), FRAMES as u32, FRAMES as u32)
        .expect("activate C plugin");
    plugin.start_processing().expect("start processing");

    plugin.set_param_value(100, 2.0).expect("queue gain=2.0");
    plugin.set_param_value(200, 0.25).expect("queue bias=0.25");

    let mut rng = XorShift64::new(0xC1A9_1211_0000_0001);
    let input_samples: Vec<f32> = (0..(FRAMES * CHANNELS))
        .map(|_| rng.next_f32_nonzero())
        .collect();

    let mut block1 =
        Block::from_interleaved(FRAMES, CHANNELS, SAMPLE_RATE, input_samples.clone()).unwrap();
    let out_events = plugin
        .process_block_with_events(&mut block1, &[])
        .expect("process block 1");

    // Verify plugin pushed CLAP_EVENT_PARAM_GESTURE_END acks to clap_output_events_t.
    assert_eq!(
        out_events,
        vec![
            ClapEvent::ParamGestureEnd {
                time: 0,
                param_id: 100,
                flags: 0,
            },
            ClapEvent::ParamGestureEnd {
                time: 0,
                param_id: 200,
                flags: 0,
            },
        ]
    );
    assert_eq!(plugin.last_output_events(), out_events.as_slice());

    for (i, (&src, &dst)) in input_samples.iter().zip(block1.samples().iter()).enumerate() {
        let expected = ((f64::from(src)) * 2.0 + 0.25) as f32;
        assert_eq!(
            dst.to_bits(),
            expected.to_bits(),
            "block1 sample {i}: dst={dst} != expected={expected}"
        );
    }
    assert_eq!(plugin.get_param_value(100).unwrap(), 2.0);
    assert_eq!(plugin.get_param_value(200).unwrap(), 0.25);

    // 5. Verify sample-accurate mid-block parameter automation at frame 32
    let mut block2 =
        Block::from_interleaved(FRAMES, CHANNELS, SAMPLE_RATE, input_samples.clone()).unwrap();
    let mid_events = [ClapEvent::ParamValue {
        time: 32,
        param_id: 100,
        value: 0.5,
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        flags: CLAP_EVENT_IS_LIVE,
    }];
    let mut late = mid_events[0].clone();
    let ClapEvent::ParamValue { time, .. } = &mut late else { unreachable!() };
    *time = FRAMES as u32;
    assert!(matches!(
        plugin.process_block_with_events(&mut block2, &[late]),
        Err(DspError::InvalidConfig(_))
    ));
    assert_eq!(block2.samples(), input_samples);
    let mut invalid = mid_events[0].clone();
    let ClapEvent::ParamValue { value, .. } = &mut invalid else { unreachable!() };
    *value = f64::NAN;
    plugin.queue_event(invalid);
    assert!(matches!(plugin.process_block(&mut block2), Err(DspError::InvalidConfig(_))));
    assert_eq!(block2.samples(), input_samples);
    assert_eq!(plugin.get_param_value(100).unwrap(), 2.0);
    plugin
        .process_block_with_events(&mut block2, &mid_events)
        .expect("process block 2 with mid-block event");
    for f in 0..FRAMES {
        let active_gain = if f < 32 { 2.0 } else { 0.5 };
        for ch in 0..CHANNELS {
            let idx = f * CHANNELS + ch;
            let expected = (f64::from(input_samples[idx]) * active_gain + 0.25) as f32;
            assert_eq!(
                block2.samples()[idx].to_bits(),
                expected.to_bits(),
                "mid-block sample frame={f} ch={ch}"
            );
        }
    }

    // Failures must leave the caller's block dry and clear the last event acknowledgement.
    assert_eq!(plugin.last_output_events(), &[ClapEvent::ParamGestureEnd { time: 32, param_id: 100, flags: 0 }]);
    for (marker, reason) in [(-9.0, "CLAP_PROCESS_ERROR"), (-10.0, "status 99"), (-11.0, "non-finite")] {
        let mut dry = block2.clone();
        dry.samples_mut()[0] = marker;
        let mut attempt = dry.clone();
        let error = plugin.process_block(&mut attempt).unwrap_err();
        assert!(matches!(error, DspError::PluginError(ref msg) if msg.contains(reason)), "{error}");
        assert_eq!(attempt, dry);
        assert!(plugin.last_output_events().is_empty());
    }
    // 6. Save state via clap.state, mutate/reset state, restore state, and verify identical audio!
    assert!(plugin.supports_state());
    plugin.stop_processing();
    plugin.set_param_value(100, 1.5).unwrap();
    plugin.set_param_value(200, -0.125).unwrap();
    plugin.flush_params().expect("flush params");
    assert_eq!(plugin.get_param_value(100).unwrap(), 1.5);
    assert_eq!(plugin.get_param_value(200).unwrap(), -0.125);

    let saved_state = plugin.save_state().expect("save_state");
    assert!(!saved_state.is_empty());

    let mut reference_block =
        Block::from_interleaved(FRAMES, CHANNELS, SAMPLE_RATE, input_samples.clone()).unwrap();
    plugin
        .process_block(&mut reference_block)
        .expect("process reference block");

    // Mutate parameters to something completely different.
    plugin.set_param_value(100, 0.25).unwrap();
    plugin.set_param_value(200, 0.75).unwrap();
    let mut mutated_block =
        Block::from_interleaved(FRAMES, CHANNELS, SAMPLE_RATE, input_samples.clone()).unwrap();
    plugin
        .process_block(&mut mutated_block)
        .expect("process mutated block");
    assert_ne!(mutated_block.samples(), reference_block.samples());
    assert_eq!(plugin.get_param_value(100).unwrap(), 0.25);
    assert_eq!(plugin.get_param_value(200).unwrap(), 0.75);

    // Restore saved state and verify parameters & audio match bit-for-bit!
    plugin.stop_processing();
    plugin.load_state(&saved_state).expect("load_state");
    assert_eq!(plugin.get_param_value(100).unwrap(), 1.5);
    assert_eq!(plugin.get_param_value(200).unwrap(), -0.125);

    let mut restored_block =
        Block::from_interleaved(FRAMES, CHANNELS, SAMPLE_RATE, input_samples).unwrap();
    plugin
        .process_block(&mut restored_block)
        .expect("process restored block");
    assert_eq!(
        restored_block.samples(),
        reference_block.samples(),
        "restored state must reproduce identical DSP output"
    );

    // Verify corrupt state fails loudly.
    plugin.stop_processing();
    let bad_state_err = plugin
        .load_state(b"BAD!")
        .expect_err("corrupt state must return Err");
    assert!(matches!(bad_state_err, DspError::PluginError(_)));
}

#[test]
fn c_fixture_supports_clap_and_shared_lib_extensions_with_refcounted_lifecycle() {
    let include_dir = resolve_clap_include_dir().expect("resolve CLAP include dir");
    let compiler = resolve_c_compiler();
    let fixture_src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("clap_lifecycle_probe.c");
    assert!(
        fixture_src.is_file(),
        "missing C fixture at {}",
        fixture_src.display()
    );

    let temp = TempDirGuard::new("audio_dsp_clap_lifecycle");
    let clap_path = temp.path().join("lifecycle_probe.clap");
    let shared_path = temp
        .path()
        .join(format!("lifecycle_probe{}", std::env::consts::DLL_SUFFIX));
    compile_c_shared_library(&compiler, &include_dir, &fixture_src, &clap_path);
    compile_c_shared_library(&compiler, &include_dir, &fixture_src, &shared_path);

    let log_path = PathBuf::from(format!("{}.lifecycle", clap_path.display()));

    {
        let mut p1 = ClapPluginInstance::load(&clap_path).expect("load .clap fixture");
        let p2 = ClapPluginInstance::load(&clap_path).expect("load second handle to same .clap");
        assert_eq!(p1.identity().id, "broadsword.test.lifecycle-probe");
        assert_eq!(p2.identity().id, "broadsword.test.lifecycle-probe");

        let log = fs::read_to_string(&log_path).expect("read lifecycle log");
        assert_eq!(
            log.lines().collect::<Vec<_>>(),
            vec!["init"],
            "simultaneous instances of the same DSO must share one clap_entry.init"
        );

        p1.activate(48_000.0, 32, 32).unwrap();
        let mut block = Block::from_interleaved(32, 2, 48_000, vec![0.5; 64]).unwrap();
        p1.process_block(&mut block).unwrap();
        assert_eq!(block.samples(), &[0.25; 64]);

        drop(p1);
        let log_after_first_drop = fs::read_to_string(&log_path).expect("read lifecycle log");
        assert_eq!(
            log_after_first_drop.lines().collect::<Vec<_>>(),
            vec!["init"],
            "dropping one of two instances must not call clap_entry.deinit yet"
        );
        drop(p2);
    }

    let log_after_both_dropped = fs::read_to_string(&log_path).expect("read lifecycle log");
    assert_eq!(
        log_after_both_dropped.lines().collect::<Vec<_>>(),
        vec!["init", "deinit"],
        "dropping the final instance must call clap_entry.deinit once"
    );

    // Reloading the same DSO after full release must re-run init/deinit cleanly.
    {
        let p3 = ClapPluginInstance::load(&clap_path).expect("reload .clap after release");
        assert_eq!(p3.identity().name, "Broadsword Lifecycle Probe");
    }
    let log_after_reload = fs::read_to_string(&log_path).expect("read lifecycle log");
    assert_eq!(
        log_after_reload.lines().collect::<Vec<_>>(),
        vec!["init", "deinit", "init", "deinit"]
    );

    // Also verify loading via the native shared-library extension (.so on Linux, .dll on Windows).
    let mut shared =
        ClapPluginInstance::load(&shared_path).expect("load native shared-lib fixture");
    assert_eq!(shared.identity().id, "broadsword.test.lifecycle-probe");
    shared.activate(48_000.0, 16, 16).unwrap();
    let mut block = Block::from_interleaved(16, 2, 48_000, vec![-0.75; 32]).unwrap();
    shared.process_block(&mut block).unwrap();
    assert_eq!(block.samples(), &[-0.375; 32]);
}

#[test]
fn out_of_process_load_plugin_probe_and_clap_path_discovery() {
    let include_dir = resolve_clap_include_dir().expect("resolve CLAP include dir");
    let compiler = resolve_c_compiler();
    let fixture_src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("clap_lifecycle_probe.c");
    let load_plugin_bin = resolve_example_binary("load_plugin");

    // 1. Out-of-process probe with Cargo-built Rust cdylib (`test_gain`).
    let rust_out = Command::new(&load_plugin_bin)
        .args(["--plugin-name", "test_gain"])
        .output()
        .expect("execute load_plugin for test_gain");
    let rust_stdout = String::from_utf8_lossy(&rust_out.stdout);
    assert!(
        rust_out.status.success(),
        "load_plugin --plugin-name test_gain failed ({}):\nstdout: {rust_stdout}\nstderr: {}",
        rust_out.status,
        String::from_utf8_lossy(&rust_out.stderr)
    );
    assert!(
        rust_stdout.contains("load_plugin: ok plugin=audio-dsp-test-gain"),
        "unexpected stdout: {rust_stdout}"
    );

    // 2. Out-of-process probe with compiled C `.clap` fixture via explicit `--plugin` path.
    let temp = TempDirGuard::new("audio_dsp_clap_probe");
    let clap_root = temp.path().join("clap_store");
    let nested_dir = clap_root.join("broadsword");
    fs::create_dir_all(&nested_dir).expect("create nested CLAP dir");
    let clap_file = nested_dir.join("probe_gain.clap");
    compile_c_shared_library(&compiler, &include_dir, &fixture_src, &clap_file);

    let discovered = discover_clap_plugins_in(std::slice::from_ref(&clap_root));
    assert_eq!(discovered, vec![std::path::absolute(&clap_file).unwrap()]);

    let direct_out = Command::new(&load_plugin_bin)
        .arg("--plugin")
        .arg(&clap_file)
        .output()
        .expect("execute load_plugin --plugin");
    let direct_stdout = String::from_utf8_lossy(&direct_out.stdout);
    assert!(
        direct_out.status.success(),
        "load_plugin --plugin failed ({}):\nstdout: {direct_stdout}\nstderr: {}",
        direct_out.status,
        String::from_utf8_lossy(&direct_out.stderr)
    );
    assert!(
        direct_stdout.contains("load_plugin: ok plugin=broadsword.test.lifecycle-probe"),
        "unexpected stdout: {direct_stdout}"
    );

    // 3. Out-of-process probe resolving `--plugin-name probe_gain` strictly via `CLAP_PATH`.
    let empty_target = temp.path().join("empty_target");
    fs::create_dir_all(&empty_target).expect("create empty target dir");
    let clap_path_out = Command::new(&load_plugin_bin)
        .env("CLAP_PATH", &clap_root)
        .env("CARGO_TARGET_DIR", &empty_target)
        .args(["--plugin-name", "probe_gain"])
        .output()
        .expect("execute load_plugin via CLAP_PATH");
    let clap_path_stdout = String::from_utf8_lossy(&clap_path_out.stdout);
    assert!(
        clap_path_out.status.success(),
        "load_plugin via CLAP_PATH failed ({}):\nstdout: {clap_path_stdout}\nstderr: {}",
        clap_path_out.status,
        String::from_utf8_lossy(&clap_path_out.stderr)
    );
    assert!(
        clap_path_stdout.contains("load_plugin: ok plugin=broadsword.test.lifecycle-probe"),
        "unexpected stdout: {clap_path_stdout}"
    );

    // 3b. Out-of-process probe resolving both a differently named `.clap` symlink and its
    //     target via `CLAP_PATH` without duplicating discovery entries.
    #[cfg(unix)]
    {
        let symlink_clap_root = temp.path().join("clap_links");
        fs::create_dir_all(&symlink_clap_root).expect("create symlink CLAP dir");
        let aliased_link = symlink_clap_root.join("aliased_probe.clap");
        std::os::unix::fs::symlink(&clap_file, &aliased_link)
            .expect("symlink differently named .clap fixture");

        let combined_search_dirs = vec![symlink_clap_root.clone(), clap_root.clone()];
        assert_eq!(
            discover_clap_plugins_in(&combined_search_dirs),
            vec![std::path::absolute(&aliased_link).unwrap()],
            "combined discovery must deduplicate symlink and target to one entry"
        );
        let combined_clap_path = std::env::join_paths(&combined_search_dirs)
            .expect("join symlink and target CLAP_PATH entries");

        let symlink_out = Command::new(&load_plugin_bin)
            .env("CLAP_PATH", &combined_clap_path)
            .env("CARGO_TARGET_DIR", &empty_target)
            .args(["--plugin-name", "aliased_probe"])
            .output()
            .expect("execute load_plugin for symlinked .clap via CLAP_PATH");
        let symlink_stdout = String::from_utf8_lossy(&symlink_out.stdout);
        assert!(
            symlink_out.status.success(),
            "load_plugin --plugin-name aliased_probe failed ({}):\nstdout: {symlink_stdout}\nstderr: {}",
            symlink_out.status,
            String::from_utf8_lossy(&symlink_out.stderr)
        );
        assert!(
            symlink_stdout.contains("load_plugin: ok plugin=broadsword.test.lifecycle-probe"),
            "unexpected symlink stdout: {symlink_stdout}"
        );
        let alias_log_path = PathBuf::from(format!("{}.lifecycle", aliased_link.display()));
        let alias_log = fs::read_to_string(&alias_log_path).expect("read aliased lifecycle log");
        assert_eq!(alias_log.lines().collect::<Vec<_>>(), vec!["init", "deinit"]);

        let target_log_path = PathBuf::from(format!("{}.lifecycle", clap_file.display()));
        let target_log_before = fs::read_to_string(&target_log_path)
            .expect("read target lifecycle log before combined probe");
        let target_lines_before = target_log_before.lines().count();

        let target_via_combined_out = Command::new(&load_plugin_bin)
            .env("CLAP_PATH", &combined_clap_path)
            .env("CARGO_TARGET_DIR", &empty_target)
            .args(["--plugin-name", "probe_gain"])
            .output()
            .expect("execute load_plugin for target .clap via combined CLAP_PATH");
        let target_via_combined_stdout = String::from_utf8_lossy(&target_via_combined_out.stdout);
        assert!(
            target_via_combined_out.status.success(),
            "load_plugin --plugin-name probe_gain with earlier symlink in CLAP_PATH failed ({}):\nstdout: {target_via_combined_stdout}\nstderr: {}",
            target_via_combined_out.status,
            String::from_utf8_lossy(&target_via_combined_out.stderr)
        );
        assert!(
            target_via_combined_stdout
                .contains("load_plugin: ok plugin=broadsword.test.lifecycle-probe"),
            "unexpected combined target stdout: {target_via_combined_stdout}"
        );
        let target_log_after = fs::read_to_string(&target_log_path)
            .expect("read target lifecycle log after combined probe");
        let target_lines_after: Vec<_> = target_log_after.lines().collect();
        assert_eq!(
            &target_lines_after[target_lines_before..],
            &["init", "deinit"],
            "resolving target name must pass target path to clap_entry.init"
        );
        let alias_log_after =
            fs::read_to_string(&alias_log_path).expect("re-read aliased lifecycle log");
        assert_eq!(
            alias_log_after.lines().collect::<Vec<_>>(),
            vec!["init", "deinit"]
        );
    }

    // 4. Negative control: missing plugin fails loudly with non-zero exit code.
    let missing_out = Command::new(&load_plugin_bin)
        .env("CLAP_PATH", &clap_root)
        .env("CARGO_TARGET_DIR", &empty_target)
        .args(["--plugin-name", "no_such_plugin_nx1"])
        .output()
        .expect("execute load_plugin for missing plugin");
    assert!(!missing_out.status.success());
    let missing_stdout = String::from_utf8_lossy(&missing_out.stdout);
    assert!(
        missing_stdout.contains("load_plugin: FAIL missing plugin no_such_plugin_nx1"),
        "unexpected missing stdout: {missing_stdout}"
    );

    // 5. Standard OS CLAP search paths include the documented Linux defaults on Linux.
    let default_paths = clap_search_paths();
    #[cfg(target_os = "linux")]
    {
        assert!(
            default_paths.iter().any(|p| p == Path::new("/usr/lib/clap")),
            "Linux CLAP search paths must include /usr/lib/clap: {default_paths:?}"
        );
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let expected_user_dir = PathBuf::from(home).join(".clap");
            assert!(
                default_paths.iter().any(|p| p == &expected_user_dir),
                "Linux CLAP search paths must include ~/.clap: {default_paths:?}"
            );
        }
    }
    #[cfg(windows)]
    {
        if let Some(common) = std::env::var_os("COMMONPROGRAMFILES")
            .or_else(|| std::env::var_os("CommonProgramFiles"))
            .filter(|v| !v.is_empty())
        {
            let expected_common_dir = PathBuf::from(common).join("CLAP");
            assert!(
                default_paths.iter().any(|p| p == &expected_common_dir),
                "Windows CLAP search paths must include %COMMONPROGRAMFILES%\\CLAP: {default_paths:?}"
            );
        }
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            let expected_user_dir = PathBuf::from(local_app_data)
                .join("Programs")
                .join("Common")
                .join("CLAP");
            assert!(
                default_paths.iter().any(|p| p == &expected_user_dir),
                "Windows CLAP search paths must include %LOCALAPPDATA%\\Programs\\Common\\CLAP: {default_paths:?}"
            );
        }
    }
}
