//! Plugin ABI v1 version negotiation and frozen x86_64 C struct layout checks (`d20`, `d21`).

use core::mem::{align_of, offset_of, size_of};
use editor_shell::plugin_abi::{
    negotiate, AbiError, AbiVersion, BsBuf, BsHostV1, BsPluginV1,
};
use std::path::PathBuf;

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
        Err(AbiError::AbiMajorMismatch { expected: 1, got: 2 })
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
