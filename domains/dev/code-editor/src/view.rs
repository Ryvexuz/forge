use crate::edit::{Document, EditOp};
use crate::error::EditorError;
use crate::highlight::{HighlightSpan, Highlighter};

pub const HOST_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportRequest {
    pub protocol_version: u32,
    pub document_revision: u64,
    pub start_line: usize,
    pub line_count: usize,
    pub max_bytes_per_line: usize,
    pub include_highlights: bool,
}

impl ViewportRequest {
    pub fn new(
        document_revision: u64,
        start_line: usize,
        line_count: usize,
        max_bytes_per_line: usize,
        include_highlights: bool,
    ) -> Self {
        Self {
            protocol_version: HOST_PROTOCOL_VERSION,
            document_revision,
            start_line,
            line_count,
            max_bytes_per_line,
            include_highlights,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportLine {
    pub line_index: usize,
    pub byte_offset: usize,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportSnapshot {
    pub protocol_version: u32,
    pub document_revision: u64,
    pub total_lines: usize,
    pub lines: Vec<ViewportLine>,
    pub spans: Vec<HighlightSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEditEvent {
    pub protocol_version: u32,
    pub seq_id: u64,
    pub expected_revision: u64,
    pub submitted_at_us: u64,
    pub ops: Vec<EditOp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameAck {
    pub protocol_version: u32,
    pub seq_id: u64,
    pub document_revision: u64,
    pub presented_at_us: u64,
}

pub fn build_viewport_snapshot(
    doc: &Document,
    highlighter: Option<&Highlighter>,
    req: &ViewportRequest,
    max_frame_bytes: usize,
) -> Result<ViewportSnapshot, EditorError> {
    if req.protocol_version != HOST_PROTOCOL_VERSION {
        return Err(EditorError::ProtocolError(format!(
            "unsupported host protocol version {} (expected {HOST_PROTOCOL_VERSION})",
            req.protocol_version
        )));
    }
    if req.document_revision != doc.revision() {
        return Err(EditorError::ProtocolError(format!(
            "viewport request revision {} != current {}",
            req.document_revision,
            doc.revision()
        )));
    }

    let buf = doc.buffer();
    let sliced = buf.viewport_slice(req.start_line, req.line_count, req.max_bytes_per_line)?;
    let mut lines = Vec::with_capacity(sliced.len());
    let mut total_text_bytes = 0usize;
    let mut min_offset = usize::MAX;
    let mut max_offset = 0usize;

    for (line_index, byte_offset, text, truncated) in sliced {
        total_text_bytes = total_text_bytes.saturating_add(text.len());
        if total_text_bytes > max_frame_bytes {
            return Err(EditorError::BudgetExceeded(format!(
                "viewport snapshot text size exceeds host_frame_bytes {max_frame_bytes}"
            )));
        }
        min_offset = min_offset.min(byte_offset);
        max_offset = max_offset.max(byte_offset + text.len());
        lines.push(ViewportLine {
            line_index,
            byte_offset,
            text,
            truncated,
        });
    }

    let spans = if req.include_highlights {
        if let (Some(hl), false) = (highlighter, lines.is_empty()) {
            if min_offset < max_offset {
                hl.query_range(buf, min_offset, max_offset)?
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    Ok(ViewportSnapshot {
        protocol_version: HOST_PROTOCOL_VERSION,
        document_revision: doc.revision(),
        total_lines: buf.len_lines(),
        lines,
        spans,
    })
}

pub fn validate_host_edit_event(
    event: &HostEditEvent,
    current_revision: u64,
    max_frame_bytes: usize,
) -> Result<(), EditorError> {
    if event.protocol_version != HOST_PROTOCOL_VERSION {
        return Err(EditorError::ProtocolError(format!(
            "unsupported host edit protocol version {}",
            event.protocol_version
        )));
    }
    if event.expected_revision != current_revision {
        return Err(EditorError::ProtocolError(format!(
            "stale host edit revision {} != current {current_revision}",
            event.expected_revision
        )));
    }
    let total_payload: usize = event.ops.iter().map(|op| op.text.len()).sum();
    if total_payload > max_frame_bytes {
        return Err(EditorError::InsertTooLarge {
            bytes: total_payload,
            max: max_frame_bytes,
        });
    }
    Ok(())
}

pub fn validate_frame_ack(ack: &FrameAck, event: &HostEditEvent) -> Result<u64, EditorError> {
    if ack.protocol_version != HOST_PROTOCOL_VERSION {
        return Err(EditorError::ProtocolError(format!(
            "unsupported host frame ack version {}",
            ack.protocol_version
        )));
    }
    if ack.seq_id != event.seq_id {
        return Err(EditorError::ProtocolError(format!(
            "frame ack seq_id {} != event seq_id {}",
            ack.seq_id, event.seq_id
        )));
    }
    if ack.presented_at_us < event.submitted_at_us {
        return Err(EditorError::ProtocolError(format!(
            "frame ack timestamp {} < submitted {}",
            ack.presented_at_us, event.submitted_at_us
        )));
    }
    Ok(ack.presented_at_us - event.submitted_at_us)
}
