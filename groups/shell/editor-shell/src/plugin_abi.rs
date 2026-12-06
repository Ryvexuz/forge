//! C ABI v1 (`#[repr(C)]`) structs and version negotiation (no `unsafe`).

use core::ffi::c_void;
use core::fmt;
use core::mem::size_of;

pub const BS_ABI_MAJOR: u32 = 1;
pub const BS_ABI_MINOR: u32 = 0;

pub const BS_OK: i32 = 0;
pub const BS_ERR_INVALID_ARG: i32 = -1;
pub const BS_ERR_ABI_MAJOR_MISMATCH: i32 = -2;
pub const BS_ERR_STRUCT_TOO_SMALL: i32 = -3;
pub const BS_ERR_INVALID_HEADER: i32 = -4;
pub const BS_ERR_INTERNAL: i32 = -5;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BsBuf {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

impl BsBuf {
    pub const fn empty() -> Self {
        Self {
            ptr: core::ptr::null_mut(),
            len: 0,
            cap: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BsHostV1 {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
    pub reserved: u32,
    pub ctx: *mut c_void,
    pub send: Option<extern "C" fn(ctx: *mut c_void, bytes: *const u8, len: usize) -> i32>,
    pub log: Option<extern "C" fn(ctx: *mut c_void, level: u32, msg: *const u8, len: usize)>,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BsPluginV1 {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
    pub reserved: u32,
    pub ctx: *mut c_void,
    pub describe: Option<extern "C" fn(ctx: *mut c_void, out: *mut BsBuf) -> i32>,
    pub call: Option<
        extern "C" fn(ctx: *mut c_void, bytes: *const u8, len: usize, out: *mut BsBuf) -> i32,
    >,
    pub free_buf: Option<extern "C" fn(ctx: *mut c_void, buf: *mut BsBuf)>,
    pub shutdown: Option<extern "C" fn(ctx: *mut c_void)>,
}

impl Default for BsPluginV1 {
    fn default() -> Self {
        Self {
            abi_major: 0,
            abi_minor: 0,
            struct_size: 0,
            reserved: 0,
            ctx: core::ptr::null_mut(),
            describe: None,
            call: None,
            free_buf: None,
            shutdown: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbiVersion {
    pub major: u32,
    pub minor: u32,
    pub struct_size: u32,
}

impl AbiVersion {
    pub fn host_current() -> Self {
        Self {
            major: BS_ABI_MAJOR,
            minor: BS_ABI_MINOR,
            struct_size: size_of::<BsPluginV1>() as u32,
        }
    }

    pub fn from_plugin(p: &BsPluginV1) -> Self {
        Self {
            major: p.abi_major,
            minor: p.abi_minor,
            struct_size: p.struct_size,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NegotiatedAbi {
    pub major: u32,
    pub effective_minor: u32,
    pub extra_minor_features_unavailable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiError {
    InvalidHeader { major: u32, struct_size: u32 },
    AbiMajorMismatch { expected: u32, got: u32 },
    StructTooSmall { min_required: u32, got: u32 },
}

impl AbiError {
    pub fn code_str(&self) -> &'static str {
        match self {
            Self::InvalidHeader { .. } => "invalid_header",
            Self::AbiMajorMismatch { .. } => "abi_major_mismatch",
            Self::StructTooSmall { .. } => "struct_too_small",
        }
    }
}

impl fmt::Display for AbiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHeader { major, struct_size } => write!(
                f,
                "invalid_header: abi_major={major} struct_size={struct_size}"
            ),
            Self::AbiMajorMismatch { expected, got } => write!(
                f,
                "abi_major_mismatch: expected major {expected}, got {got}"
            ),
            Self::StructTooSmall { min_required, got } => write!(
                f,
                "struct_too_small: expected at least {min_required} bytes, got {got}"
            ),
        }
    }
}

impl std::error::Error for AbiError {}

pub fn min_plugin_struct_size_for_minor(_minor: u32) -> u32 {
    size_of::<BsPluginV1>() as u32
}

pub fn negotiate(host: AbiVersion, plugin: AbiVersion) -> Result<NegotiatedAbi, AbiError> {
    if host.major == 0
        || host.struct_size == 0
        || plugin.major == 0
        || plugin.struct_size == 0
    {
        return Err(AbiError::InvalidHeader {
            major: plugin.major,
            struct_size: plugin.struct_size,
        });
    }
    if plugin.major != host.major {
        return Err(AbiError::AbiMajorMismatch {
            expected: host.major,
            got: plugin.major,
        });
    }
    let effective_minor = host.minor.min(plugin.minor);
    let min_required = min_plugin_struct_size_for_minor(effective_minor);
    if plugin.struct_size < min_required {
        return Err(AbiError::StructTooSmall {
            min_required,
            got: plugin.struct_size,
        });
    }
    Ok(NegotiatedAbi {
        major: host.major,
        effective_minor,
        extra_minor_features_unavailable: plugin.minor > host.minor,
    })
}
