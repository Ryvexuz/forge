//! Plugin ABI v1 version negotiation and frozen x86_64 C struct layout checks (`d20`, `d21`).

#[path = "support/plugin_build.rs"]
mod plugin_build;

use core::mem::{align_of, offset_of, size_of};
use editor_shell::plugin::{PluginHost, PluginOutcome};
use editor_shell::plugin_abi::{
    AbiError, AbiVersion, BS_OK, BsBuf, BsHostV1, BsPluginV1, negotiate,
};
use editor_shell::plugin_dll::{DllError, LoadedPlugin};
use editor_shell::protocol::{
    HostCallKind, PanelInputMsg, PanelOutputMsg, ProtocolMsg, decode, encode,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[test]
fn plugin_abi_version_negotiation() {
    let host = AbiVersion {
        major: 1,
        minor: 1,
        struct_size: size_of::<BsPluginV1>() as u32,
    };

    // Same major, equal minor -> accepted
    let eq = negotiate(
        host,
        AbiVersion {
            major: 1,
            minor: 1,
            struct_size: 56,
        },
    )
    .unwrap();
    assert_eq!(eq.effective_minor, 1);
    assert!(!eq.extra_minor_features_unavailable);

    // Same major, higher plugin minor -> accepted, extra features marked unavailable
    let higher = negotiate(
        host,
        AbiVersion {
            major: 1,
            minor: 4,
            struct_size: 64,
        },
    )
    .unwrap();
    assert_eq!(higher.effective_minor, 1);
    assert!(higher.extra_minor_features_unavailable);

    // Same major, lower plugin minor -> accepted with effective_minor = 0
    let lower = negotiate(
        host,
        AbiVersion {
            major: 1,
            minor: 0,
            struct_size: 56,
        },
    )
    .unwrap();
    assert_eq!(lower.effective_minor, 0);
    assert!(!lower.extra_minor_features_unavailable);

    // Different major -> refused
    assert!(matches!(
        negotiate(
            host,
            AbiVersion {
                major: 2,
                minor: 0,
                struct_size: 56,
            }
        ),
        Err(AbiError::AbiMajorMismatch {
            expected: 1,
            got: 2
        })
    ));

    // Struct too small -> refused
    assert!(matches!(
        negotiate(
            host,
            AbiVersion {
                major: 1,
                minor: 0,
                struct_size: 24,
            }
        ),
        Err(AbiError::StructTooSmall { .. })
    ));

    // Zero / garbage header -> refused
    assert!(matches!(
        negotiate(
            host,
            AbiVersion {
                major: 0,
                minor: 0,
                struct_size: 0,
            }
        ),
        Err(AbiError::InvalidHeader { .. })
    ));
}

fn parse_c_struct_fields(header: &str, struct_name: &str) -> Vec<String> {
    let marker = format!("typedef struct {struct_name} {{");
    let start = header
        .find(&marker)
        .unwrap_or_else(|| panic!("missing '{marker}' in header"));
    let body_start = start + marker.len();
    let end_marker = format!("}} {struct_name};");
    let rel_end = header[body_start..]
        .find(&end_marker)
        .unwrap_or_else(|| panic!("missing '{end_marker}' in header"));
    let body = &header[body_start..body_start + rel_end];

    let mut fields = Vec::new();
    for line in body.lines() {
        let code = line.split("/*").next().unwrap_or("").trim();
        if code.is_empty() {
            continue;
        }
        let decl = code.split(';').next().unwrap_or("").trim();
        if decl.is_empty() {
            continue;
        }
        // Handle both `uint32_t abi_major` and `int32_t (*describe)(...)`
        let name = if let Some(paren_idx) = decl.find("(*") {
            let after = &decl[paren_idx + 2..];
            after.split(')').next().unwrap_or("").trim()
        } else {
            decl.split_ascii_whitespace()
                .last()
                .unwrap_or("")
                .trim_start_matches('*')
        };
        if !name.is_empty() {
            fields.push(name.to_string());
        }
    }
    fields
}

#[test]
fn plugin_abi_layout_frozen() {
    // Frozen sizes, alignments, and offsets documented in docs/PLUGIN_ABI.md (x86_64 Windows)
    assert_eq!(size_of::<BsBuf>(), 24);
    assert_eq!(align_of::<BsBuf>(), 8);
    assert_eq!(offset_of!(BsBuf, ptr), 0);
    assert_eq!(offset_of!(BsBuf, len), 8);
    assert_eq!(offset_of!(BsBuf, cap), 16);

    assert_eq!(size_of::<BsHostV1>(), 40);
    assert_eq!(align_of::<BsHostV1>(), 8);
    assert_eq!(offset_of!(BsHostV1, abi_major), 0);
    assert_eq!(offset_of!(BsHostV1, abi_minor), 4);
    assert_eq!(offset_of!(BsHostV1, struct_size), 8);
    assert_eq!(offset_of!(BsHostV1, reserved), 12);
    assert_eq!(offset_of!(BsHostV1, ctx), 16);
    assert_eq!(offset_of!(BsHostV1, send), 24);
    assert_eq!(offset_of!(BsHostV1, log), 32);

    assert_eq!(size_of::<BsPluginV1>(), 56);
    assert_eq!(align_of::<BsPluginV1>(), 8);
    assert_eq!(offset_of!(BsPluginV1, abi_major), 0);
    assert_eq!(offset_of!(BsPluginV1, abi_minor), 4);
    assert_eq!(offset_of!(BsPluginV1, struct_size), 8);
    assert_eq!(offset_of!(BsPluginV1, reserved), 12);
    assert_eq!(offset_of!(BsPluginV1, ctx), 16);
    assert_eq!(offset_of!(BsPluginV1, describe), 24);
    assert_eq!(offset_of!(BsPluginV1, call), 32);
    assert_eq!(offset_of!(BsPluginV1, free_buf), 40);
    assert_eq!(offset_of!(BsPluginV1, shutdown), 48);

    // Cross-check C header field names & order
    let header_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("include")
        .join("broadsword_plugin.h");
    let header = std::fs::read_to_string(header_path).expect("read broadsword_plugin.h");

    assert_eq!(
        parse_c_struct_fields(&header, "BsBuf"),
        vec!["ptr", "len", "cap"]
    );
    assert_eq!(
        parse_c_struct_fields(&header, "BsHostV1"),
        vec![
            "abi_major",
            "abi_minor",
            "struct_size",
            "reserved",
            "ctx",
            "send",
            "log"
        ]
    );
    assert_eq!(
        parse_c_struct_fields(&header, "BsPluginV1"),
        vec![
            "abi_major",
            "abi_minor",
            "struct_size",
            "reserved",
            "ctx",
            "describe",
            "call",
            "free_buf",
            "shutdown"
        ]
    );
}

#[cfg(any(windows, unix))]
fn noop_send(_: &[u8]) -> i32 {
    BS_OK
}

#[cfg(any(windows, unix))]
fn noop_log(_: u32, _: &str) {}

#[cfg(any(windows, unix))]
#[test]
fn good_plugin_direct_load_negotiate_describe_call_and_send() {
    static SEND_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn count_send(bytes: &[u8]) -> i32 {
        assert!(
            !bytes.is_empty(),
            "expected non-empty sideband edit payload"
        );
        SEND_CALLS.fetch_add(1, Ordering::SeqCst);
        BS_OK
    }

    let host_exe = Path::new(env!("CARGO_BIN_EXE_plugin_host"));
    let plugin_lib = plugin_build::ensure_example_plugin("good", Some(host_exe));

    {
        let plugin = LoadedPlugin::load(plugin_lib.path(), count_send, noop_log)
            .expect("load good plugin shared library");
        let neg = plugin.negotiated();
        assert_eq!(neg.major, 1);
        assert_eq!(neg.effective_minor, 0);
        assert!(!neg.extra_minor_features_unavailable);

        let desc_bytes = plugin.describe().expect("describe good plugin");
        match decode(&desc_bytes).expect("decode describe message") {
            ProtocolMsg::Register(reg) => {
                assert_eq!(reg.mode_id, "test.good.mode");
                assert_eq!(reg.panel_kinds, vec!["test.good.panel".to_string()]);
                assert_eq!(reg.tool_ids, vec!["test.good.tool".to_string()]);
            }
            other => panic!("expected Register message, got {other:?}"),
        }

        let draw_req = encode(&ProtocolMsg::HostCall {
            kind: HostCallKind::Draw,
            panel_id: 1,
            x: 0,
            y: 0,
            w: 300,
            h: 200,
            payload: Vec::new(),
        })
        .expect("encode Draw HostCall");
        let draw_resp = plugin.call(&draw_req).expect("call good plugin Draw");
        match decode(&draw_resp).expect("decode Draw response") {
            ProtocolMsg::Output(PanelOutputMsg::Draw(dl)) => {
                assert!(!dl.commands.is_empty(), "expected non-empty draw list");
            }
            other => panic!("expected Draw output, got {other:?}"),
        }

        let input_payload = encode(&ProtocolMsg::Input(PanelInputMsg::MouseButton {
            button: 0,
            down: true,
            x: 10,
            y: 10,
        }))
        .expect("encode input payload");
        let input_req = encode(&ProtocolMsg::HostCall {
            kind: HostCallKind::Input,
            panel_id: 1,
            x: 0,
            y: 0,
            w: 300,
            h: 200,
            payload: input_payload,
        })
        .expect("encode Input HostCall");
        let input_resp = plugin.call(&input_req).expect("call good plugin Input");
        assert!(matches!(
            decode(&input_resp).expect("decode Input response"),
            ProtocolMsg::Output(PanelOutputMsg::State(_))
        ));
        assert_eq!(SEND_CALLS.load(Ordering::SeqCst), 1);
    }
}

#[cfg(any(windows, unix))]
#[test]
fn bad_version_plugin_refused_direct_and_out_of_process() {
    let host_exe = Path::new(env!("CARGO_BIN_EXE_plugin_host"));
    let plugin_lib = plugin_build::ensure_example_plugin("bad_version", Some(host_exe));

    let direct = LoadedPlugin::load(plugin_lib.path(), noop_send, noop_log).err();
    assert!(
        matches!(
            direct,
            Some(DllError::Abi(AbiError::AbiMajorMismatch {
                expected: 1,
                got: 2
            }))
        ),
        "expected AbiMajorMismatch from bad_version plugin, got {direct:?}"
    );

    let host = PluginHost::spawn("bad_version", host_exe, plugin_lib.path(), 2_000)
        .expect("spawn plugin_host for bad_version");
    assert!(!host.is_healthy());
    assert!(
        matches!(
            &host.outcome,
            PluginOutcome::Refused { code, .. } if code == "abi_major_mismatch"
        ),
        "expected Refused(abi_major_mismatch), got {:?}",
        host.outcome
    );
}

#[cfg(any(windows, unix))]
#[test]
fn plugin_missing_entry_symbol_rejected() {
    let plugin_lib = plugin_build::compile_inline_plugin(
        "missing_entry",
        r#"
#[unsafe(no_mangle)]
pub extern "C" fn unrelated_export() -> i32 {
    42
}
"#,
    );
    let err = LoadedPlugin::load(plugin_lib.path(), noop_send, noop_log).err();
    assert!(
        matches!(err, Some(DllError::SymbolMissing("bs_plugin_entry"))),
        "expected SymbolMissing(bs_plugin_entry), got {err:?}"
    );
}

#[cfg(any(windows, unix))]
#[test]
fn plugin_entry_error_and_struct_too_small_rejected() {
    let entry_err_lib = plugin_build::compile_inline_plugin(
        "entry_err",
        r#"
use core::ffi::c_void;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bs_plugin_entry(_host: *const c_void, _out: *mut c_void) -> i32 {
    -7
}
"#,
    );
    let err = LoadedPlugin::load(entry_err_lib.path(), noop_send, noop_log).err();
    assert!(
        matches!(err, Some(DllError::EntryError(-7))),
        "expected EntryError(-7), got {err:?}"
    );

    let small_struct_lib = plugin_build::compile_inline_plugin(
        "small_struct",
        r#"
use core::ffi::c_void;

#[repr(C)]
pub struct BsPluginV1 {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
    pub reserved: u32,
    pub ctx: *mut c_void,
    pub describe: Option<extern "C" fn(*mut c_void, *mut c_void) -> i32>,
    pub call: Option<extern "C" fn(*mut c_void, *const u8, usize, *mut c_void) -> i32>,
    pub free_buf: Option<extern "C" fn(*mut c_void, *mut c_void)>,
    pub shutdown: Option<extern "C" fn(*mut c_void)>,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bs_plugin_entry(_host: *const c_void, out: *mut BsPluginV1) -> i32 {
    if out.is_null() {
        return -1;
    }
    unsafe {
        *out = BsPluginV1 {
            abi_major: 1,
            abi_minor: 0,
            struct_size: 16,
            reserved: 0,
            ctx: core::ptr::null_mut(),
            describe: None,
            call: None,
            free_buf: None,
            shutdown: None,
        };
    }
    0
}
"#,
    );
    let err = LoadedPlugin::load(small_struct_lib.path(), noop_send, noop_log).err();
    assert!(
        matches!(
            err,
            Some(DllError::Abi(AbiError::StructTooSmall { got: 16, .. }))
        ),
        "expected StructTooSmall(got: 16), got {err:?}"
    );
}

#[cfg(any(windows, unix))]
#[test]
fn plugin_drop_invokes_shutdown_before_unload() {
    static SHUTDOWN_SENT: AtomicBool = AtomicBool::new(false);
    static SHUTDOWN_LOGGED: AtomicBool = AtomicBool::new(false);

    fn on_send(bytes: &[u8]) -> i32 {
        if bytes == b"SHUTDOWN_OK" {
            SHUTDOWN_SENT.store(true, Ordering::SeqCst);
        }
        BS_OK
    }
    fn on_log(level: u32, msg: &str) {
        if level == 2 && msg == "shutdown_logged" {
            SHUTDOWN_LOGGED.store(true, Ordering::SeqCst);
        }
    }

    let plugin_lib = plugin_build::compile_inline_plugin(
        "shutdown_probe",
        r#"
use core::ffi::c_void;

#[repr(C)]
pub struct BsHostV1 {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
    pub reserved: u32,
    pub ctx: *mut c_void,
    pub send: Option<extern "C" fn(*mut c_void, *const u8, usize) -> i32>,
    pub log: Option<extern "C" fn(*mut c_void, u32, *const u8, usize)>,
}

#[repr(C)]
pub struct BsPluginV1 {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
    pub reserved: u32,
    pub ctx: *mut c_void,
    pub describe: Option<extern "C" fn(*mut c_void, *mut c_void) -> i32>,
    pub call: Option<extern "C" fn(*mut c_void, *const u8, usize, *mut c_void) -> i32>,
    pub free_buf: Option<extern "C" fn(*mut c_void, *mut c_void)>,
    pub shutdown: Option<extern "C" fn(*mut c_void)>,
}

struct Ctx {
    host_ctx: *mut c_void,
    send: Option<extern "C" fn(*mut c_void, *const u8, usize) -> i32>,
    log: Option<extern "C" fn(*mut c_void, u32, *const u8, usize)>,
}

extern "C" fn on_shutdown(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let boxed = unsafe { Box::from_raw(ctx as *mut Ctx) };
    if let Some(send_fn) = boxed.send {
        let msg = b"SHUTDOWN_OK";
        send_fn(boxed.host_ctx, msg.as_ptr(), msg.len());
    }
    if let Some(log_fn) = boxed.log {
        let msg = b"shutdown_logged";
        log_fn(boxed.host_ctx, 2, msg.as_ptr(), msg.len());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bs_plugin_entry(host: *const BsHostV1, out: *mut BsPluginV1) -> i32 {
    if host.is_null() || out.is_null() {
        return -1;
    }
    unsafe {
        let ctx = Box::into_raw(Box::new(Ctx {
            host_ctx: (*host).ctx,
            send: (*host).send,
            log: (*host).log,
        }));
        *out = BsPluginV1 {
            abi_major: 1,
            abi_minor: 0,
            struct_size: core::mem::size_of::<BsPluginV1>() as u32,
            reserved: 0,
            ctx: ctx as *mut c_void,
            describe: None,
            call: None,
            free_buf: None,
            shutdown: Some(on_shutdown),
        };
    }
    0
}
"#,
    );

    let plugin =
        LoadedPlugin::load(plugin_lib.path(), on_send, on_log).expect("load shutdown_probe plugin");
    assert!(!SHUTDOWN_SENT.load(Ordering::SeqCst));
    assert!(!SHUTDOWN_LOGGED.load(Ordering::SeqCst));
    drop(plugin);
    assert!(SHUTDOWN_SENT.load(Ordering::SeqCst));
    assert!(SHUTDOWN_LOGGED.load(Ordering::SeqCst));
}

#[cfg(any(windows, unix))]
#[test]
fn plugin_corrupt_binary_returns_load_failed() {
    let dir = std::env::temp_dir().join(format!(
        "editor_shell_corrupt_plugin_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let bad_path = dir.join(format!(
        "{}corrupt_plugin{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    std::fs::write(&bad_path, b"definitely not a valid shared object").expect("write corrupt file");
    let canon = std::fs::canonicalize(&bad_path).unwrap_or(bad_path);
    let err = LoadedPlugin::load(&canon, noop_send, noop_log).err();
    let _ = std::fs::remove_dir_all(&dir);

    #[cfg(unix)]
    assert!(
        matches!(err, Some(DllError::LoadFailedMsg(ref m)) if !m.is_empty()),
        "expected LoadFailedMsg on Unix, got {err:?}"
    );
    #[cfg(windows)]
    assert!(
        matches!(err, Some(DllError::LoadFailed(_))),
        "expected LoadFailed on Windows, got {err:?}"
    );
}
