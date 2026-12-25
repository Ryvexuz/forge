pub mod buffer;
pub mod config;
pub mod cst;
pub mod digest;
pub mod edit;
pub mod error;
pub mod fuzzy;
pub mod highlight;
pub mod indent_detect;
pub mod json;
pub mod lsp;
pub mod measurement;
pub mod session;
pub mod supervisor;
pub mod syntax;
pub mod view;
pub mod workspace_edit;

pub use buffer::{LineEnding, TextBuffer, TextSummary};
pub use config::EditorConfig;
pub use cst::{
    CstDocument, CstEdit, CstPoint, FoldKind, FoldRange, SyntaxErrorSpan, SyntaxLanguage,
};
pub use digest::{Sha256, sha256_bytes, sha256_file, sha256_hex};
pub use edit::{CursorSet, Document, EditOp, Selection, Transaction};
pub use error::EditorError;
pub use highlight::{
    CaptureKind, HighlightChunk, HighlightSpan, Highlighter, LexState, full_highlight,
};
pub use json::JsonValue;
pub use lsp::{LspWireDecoder, encode_lsp_message};
pub use measurement::{
    Budget, Judgment, MeasurementSample, available_memory_bytes, current_peak_memory_bytes, judge,
    nearest_rank_p99,
};
pub use session::{
    LspEvent, LspPosition, LspRange, LspSession, PositionEncoding, buffer_pos_to_lsp,
    decode_file_uri, lsp_pos_to_buffer,
};
pub use supervisor::ChildSupervisor;
pub use syntax::{
    EditorSyntaxBackend, EditorSyntaxCursor, EditorSyntaxNode, EditorSyntaxPoint, EditorSyntaxTree,
    TreeSitterEditorBackend,
};
pub use view::{
    FrameAck, HOST_PROTOCOL_VERSION, HostEditEvent, ViewportLine, ViewportRequest,
    ViewportSnapshot, build_viewport_snapshot, validate_frame_ack, validate_host_edit_event,
};
pub use workspace_edit::{
    FileEditReport, FileTextEdits, ParsedTextEdit, ParsedWorkspaceEdit, WorkspaceEditLimits,
    WorkspaceEditReport, apply_workspace_edit_to_disk, parse_workspace_edit,
};
