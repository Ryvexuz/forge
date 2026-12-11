pub mod buffer;
pub mod config;
pub mod cst;
pub mod digest;
pub mod edit;
pub mod error;
pub mod highlight;
pub mod json;
pub mod lsp;
pub mod measurement;
pub mod session;
pub mod supervisor;
pub mod view;

pub use buffer::{LineEnding, TextBuffer, TextSummary};
pub use config::EditorConfig;
pub use cst::{
    CstDocument, CstEdit, CstPoint, FoldKind, FoldRange, SyntaxErrorSpan, SyntaxLanguage,
};
pub use digest::{sha256_bytes, sha256_file, sha256_hex, Sha256};
pub use edit::{CursorSet, Document, EditOp, Selection, Transaction};
pub use error::EditorError;
pub use highlight::{full_highlight, CaptureKind, HighlightChunk, HighlightSpan, Highlighter, LexState};
pub use json::JsonValue;
pub use lsp::{encode_lsp_message, LspWireDecoder};
pub use measurement::{current_peak_memory_bytes, judge, nearest_rank_p99, Budget, Judgment, MeasurementSample};
pub use session::{
    buffer_pos_to_lsp, decode_file_uri, lsp_pos_to_buffer, LspEvent, LspPosition, LspRange,
    LspSession, PositionEncoding,
};
pub use supervisor::ChildSupervisor;
pub use view::{
    build_viewport_snapshot, validate_frame_ack, validate_host_edit_event, FrameAck,
    HostEditEvent, ViewportLine, ViewportRequest, ViewportSnapshot, HOST_PROTOCOL_VERSION,
};
