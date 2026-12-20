//! Broadsword Debugger & Profiler (`groups/dev/debugger-profiler`, Node 3.25).

pub mod addr_range_map;
pub mod cond_expr;
pub mod dap;
mod dap_path;
pub mod demangle;
pub mod flame_fold;
pub mod leb128;
pub mod lldb_dap;
pub mod log_histogram;
pub mod profiler;
mod rust_debug;
pub mod targets;

pub use dap::{
    DapEvent, DapRequest, DapResponse, JsonValue, decode_dap_frame, encode_dap_frame,
    format_dap_event, format_dap_response, parse_dap_request_json, parse_json, read_dap_frame,
};
pub use lldb_dap::{
    DAP_MAX_ARGUMENT_BYTES, DapBreakpoint, DapEvaluateResult, DapExitedBody, DapFunctionBreakpoint,
    DapInitializeCapabilities, DapScope, DapSetVariableResult, DapSource, DapSourceBreakpoint,
    DapStackFrame, DapStoppedBody, DapThread, DapVariable, LldbDapClient, LldbDapError,
    LldbDapEvent, clang_executable, lldb_dap_executable, query_lldb_dap_version,
    resolve_lldb_dap_dir, resolve_lldb_dap_dir_from,
};
pub use profiler::{
    CallTreeView, FrameDiff, FrameStats, PerfImportStats, ProfileDiff, StackProfiler,
};
pub use rust_debug::{DebugState, DebugStop, RustDebugSession};
pub use targets::{
    DebugTarget, LlBytecodeTarget, LlInstr, LlOp, RustFunction, RustSourceTarget, RustStmt,
    StackFrame, StopReason, TargetKind, UnifiedDebugSession,
};
