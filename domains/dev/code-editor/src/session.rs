use crate::buffer::TextBuffer;
use crate::error::EditorError;
use crate::json::JsonValue;
use std::collections::BTreeMap;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionEncoding {
    Utf8,
    Utf16,
}

impl PositionEncoding {
    pub fn from_wire(s: &str) -> Result<Self, EditorError> {
        match s {
            "utf-8" => Ok(Self::Utf8),
            "utf-16" => Ok(Self::Utf16),
            other => Err(EditorError::ProtocolError(format!(
                "unsupported position encoding '{other}'"
            ))),
        }
    }

    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16 => "utf-16",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspPosition {
    pub line: u32,
    pub character: u32,
}

impl LspPosition {
    pub fn to_json(self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("line".to_string(), JsonValue::Integer(self.line as i64));
        map.insert(
            "character".to_string(),
            JsonValue::Integer(self.character as i64),
        );
        JsonValue::Object(map)
    }

    pub fn from_json(val: &JsonValue) -> Result<Self, EditorError> {
        let obj = val
            .as_object()
            .ok_or_else(|| EditorError::ProtocolError("LSP position must be an object".into()))?;
        let line_i = obj
            .get("line")
            .and_then(JsonValue::as_i64)
            .ok_or_else(|| EditorError::ProtocolError("missing/invalid position.line".into()))?;
        let char_i = obj
            .get("character")
            .and_then(JsonValue::as_i64)
            .ok_or_else(|| {
                EditorError::ProtocolError("missing/invalid position.character".into())
            })?;
        let line = u32::try_from(line_i).map_err(|_| {
            EditorError::ProtocolError(format!("position.line out of u32 range: {line_i}"))
        })?;
        let character = u32::try_from(char_i).map_err(|_| {
            EditorError::ProtocolError(format!("position.character out of u32 range: {char_i}"))
        })?;
        Ok(Self { line, character })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspRange {
    pub start: LspPosition,
    pub end: LspPosition,
}

impl LspRange {
    pub fn from_json(val: &JsonValue) -> Result<Self, EditorError> {
        let obj = val
            .as_object()
            .ok_or_else(|| EditorError::ProtocolError("LSP range must be an object".into()))?;
        let start = obj
            .get("start")
            .ok_or_else(|| EditorError::ProtocolError("missing range.start".into()))
            .and_then(LspPosition::from_json)?;
        let end = obj
            .get("end")
            .ok_or_else(|| EditorError::ProtocolError("missing range.end".into()))
            .and_then(LspPosition::from_json)?;
        Ok(Self { start, end })
    }
}

pub fn buffer_pos_to_lsp(
    buf: &TextBuffer,
    byte_offset: usize,
    enc: PositionEncoding,
) -> Result<LspPosition, EditorError> {
    buf.validate_char_boundary(byte_offset)?;
    let (line, _char_col, utf16_col) = buf.byte_to_line_col(byte_offset)?;
    let line_start = buf.line_start_byte(line)?;
    let col = match enc {
        PositionEncoding::Utf8 => byte_offset - line_start,
        PositionEncoding::Utf16 => utf16_col,
    };
    let line_u32 = u32::try_from(line)
        .map_err(|_| EditorError::ProtocolError("line index exceeds u32".into()))?;
    let col_u32 = u32::try_from(col)
        .map_err(|_| EditorError::ProtocolError("column index exceeds u32".into()))?;
    Ok(LspPosition {
        line: line_u32,
        character: col_u32,
    })
}

pub fn lsp_pos_to_buffer(
    buf: &TextBuffer,
    pos: LspPosition,
    enc: PositionEncoding,
) -> Result<usize, EditorError> {
    let line = pos.line as usize;
    let col = pos.character as usize;
    let line_range = buf.line_byte_range(line)?;
    match enc {
        PositionEncoding::Utf8 => {
            let line_len = line_range.end - line_range.start;
            if col > line_len {
                return Err(EditorError::OutOfBounds {
                    offset: col,
                    len: line_len,
                });
            }
            let target = line_range.start + col;
            buf.validate_char_boundary(target)?;
            Ok(target)
        }
        PositionEncoding::Utf16 => buf.line_utf16_col_to_byte(line, col),
    }
}

pub fn decode_file_uri(uri: &str) -> Result<String, EditorError> {
    let rest = uri.strip_prefix("file://").ok_or_else(|| {
        EditorError::ProtocolError(format!("expected file:// URI, got '{uri}'"))
    })?;
    let bytes = rest.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(EditorError::ProtocolError(format!(
                    "truncated percent-encoding in URI '{uri}'"
                )));
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                .map_err(|_| EditorError::ProtocolError("invalid URI percent bytes".into()))?;
            let val = u8::from_str_radix(hex, 16).map_err(|_| {
                EditorError::ProtocolError(format!("invalid hex escape '%{hex}' in URI"))
            })?;
            if val == 0 {
                return Err(EditorError::ProtocolError("NUL byte in URI".into()));
            }
            decoded.push(val);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(decoded)
        .map_err(|_| EditorError::ProtocolError("decoded URI is not valid UTF-8".into()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingRequest {
    method: String,
    doc_uri: Option<String>,
    sent_doc_version: Option<i64>,
    cancelled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LspEvent {
    Notification {
        method: String,
        params: JsonValue,
    },
    Response {
        id: i64,
        method: String,
        result: JsonValue,
    },
    CancelledIgnored {
        id: i64,
        method: String,
    },
}

#[derive(Debug, Clone)]
pub struct LspSession {
    next_request_id: i64,
    in_flight: BTreeMap<i64, PendingRequest>,
    doc_versions: BTreeMap<String, i64>,
    encoding: PositionEncoding,
    initialized: bool,
    shutdown_sent: bool,
}

impl Default for LspSession {
    fn default() -> Self {
        Self::new()
    }
}

impl LspSession {
    pub fn new() -> Self {
        Self {
            next_request_id: 1,
            in_flight: BTreeMap::new(),
            doc_versions: BTreeMap::new(),
            encoding: PositionEncoding::Utf16,
            initialized: false,
            shutdown_sent: false,
        }
    }

    pub fn encoding(&self) -> PositionEncoding {
        self.encoding
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub fn is_shutdown_sent(&self) -> bool {
        self.shutdown_sent
    }

    pub fn document_version(&self, uri: &str) -> Option<i64> {
        self.doc_versions.get(uri).copied()
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    fn alloc_request(
        &mut self,
        method: &str,
        doc_uri: Option<String>,
        sent_doc_version: Option<i64>,
        params: JsonValue,
    ) -> (i64, JsonValue) {
        let id = self.next_request_id;
        self.next_request_id += 1;
        self.in_flight.insert(
            id,
            PendingRequest {
                method: method.to_string(),
                doc_uri,
                sent_doc_version,
                cancelled: false,
            },
        );
        let mut msg = BTreeMap::new();
        msg.insert("jsonrpc".to_string(), JsonValue::String("2.0".to_string()));
        msg.insert("id".to_string(), JsonValue::Integer(id));
        msg.insert("method".to_string(), JsonValue::String(method.to_string()));
        msg.insert("params".to_string(), params);
        (id, JsonValue::Object(msg))
    }

    pub fn begin_initialize(&mut self, root_uri: Option<&str>) -> (i64, JsonValue) {
        let mut general = BTreeMap::new();
        general.insert(
            "positionEncodings".to_string(),
            JsonValue::Array(vec![
                JsonValue::String("utf-8".to_string()),
                JsonValue::String("utf-16".to_string()),
            ]),
        );
        let mut caps = BTreeMap::new();
        caps.insert("general".to_string(), JsonValue::Object(general));

        let mut params = BTreeMap::new();
        params.insert(
            "processId".to_string(),
            JsonValue::Integer(std::process::id() as i64),
        );
        params.insert(
            "rootUri".to_string(),
            match root_uri {
                Some(u) => JsonValue::String(u.to_string()),
                None => JsonValue::Null,
            },
        );
        params.insert("capabilities".to_string(), JsonValue::Object(caps));
        self.alloc_request("initialize", None, None, JsonValue::Object(params))
    }

    pub fn initialized_notification(&self) -> JsonValue {
        make_notification("initialized", JsonValue::Object(BTreeMap::new()))
    }

    pub fn did_open(
        &mut self,
        uri: &str,
        language_id: &str,
        version: i64,
        text: &str,
    ) -> Result<JsonValue, EditorError> {
        if version < 0 {
            return Err(EditorError::ProtocolError(
                "document version cannot be negative".into(),
            ));
        }
        self.doc_versions.insert(uri.to_string(), version);

        let mut doc = BTreeMap::new();
        doc.insert("uri".to_string(), JsonValue::String(uri.to_string()));
        doc.insert(
            "languageId".to_string(),
            JsonValue::String(language_id.to_string()),
        );
        doc.insert("version".to_string(), JsonValue::Integer(version));
        doc.insert("text".to_string(), JsonValue::String(text.to_string()));

        let mut params = BTreeMap::new();
        params.insert("textDocument".to_string(), JsonValue::Object(doc));
        Ok(make_notification(
            "textDocument/didOpen",
            JsonValue::Object(params),
        ))
    }

    pub fn did_change(
        &mut self,
        uri: &str,
        new_version: i64,
        full_text: &str,
    ) -> Result<JsonValue, EditorError> {
        let prev = self.doc_versions.get(uri).copied().ok_or_else(|| {
            EditorError::ProtocolError(format!("didChange for unopened document '{uri}'"))
        })?;
        if new_version <= prev {
            return Err(EditorError::ProtocolError(format!(
                "non-monotonic document version {new_version} <= {prev}"
            )));
        }
        self.doc_versions.insert(uri.to_string(), new_version);

        let mut doc_id = BTreeMap::new();
        doc_id.insert("uri".to_string(), JsonValue::String(uri.to_string()));
        doc_id.insert("version".to_string(), JsonValue::Integer(new_version));

        let mut change = BTreeMap::new();
        change.insert("text".to_string(), JsonValue::String(full_text.to_string()));

        let mut params = BTreeMap::new();
        params.insert("textDocument".to_string(), JsonValue::Object(doc_id));
        params.insert(
            "contentChanges".to_string(),
            JsonValue::Array(vec![JsonValue::Object(change)]),
        );
        Ok(make_notification(
            "textDocument/didChange",
            JsonValue::Object(params),
        ))
    }

    pub fn begin_completion(
        &mut self,
        uri: &str,
        pos: LspPosition,
    ) -> Result<(i64, JsonValue), EditorError> {
        let ver = self.doc_versions.get(uri).copied().ok_or_else(|| {
            EditorError::ProtocolError(format!("completion for unopened document '{uri}'"))
        })?;
        let params = text_doc_position_params(uri, pos);
        Ok(self.alloc_request(
            "textDocument/completion",
            Some(uri.to_string()),
            Some(ver),
            params,
        ))
    }

    pub fn begin_definition(
        &mut self,
        uri: &str,
        pos: LspPosition,
    ) -> Result<(i64, JsonValue), EditorError> {
        let ver = self.doc_versions.get(uri).copied().ok_or_else(|| {
            EditorError::ProtocolError(format!("definition for unopened document '{uri}'"))
        })?;
        let params = text_doc_position_params(uri, pos);
        Ok(self.alloc_request(
            "textDocument/definition",
            Some(uri.to_string()),
            Some(ver),
            params,
        ))
    }

    /// Builds a `textDocument/rename` request for an open document. The response is a
    /// `WorkspaceEdit` (see [`crate::workspace_edit::parse_workspace_edit`]); like other
    /// document requests it is rejected as stale if the document changes before it arrives.
    pub fn begin_rename(
        &mut self,
        uri: &str,
        pos: LspPosition,
        new_name: &str,
    ) -> Result<(i64, JsonValue), EditorError> {
        let ver = self.doc_versions.get(uri).copied().ok_or_else(|| {
            EditorError::ProtocolError(format!("rename for unopened document '{uri}'"))
        })?;
        if new_name.is_empty() {
            return Err(EditorError::ProtocolError(
                "rename newName cannot be empty".into(),
            ));
        }
        let mut params = text_doc_position_params(uri, pos);
        if let JsonValue::Object(map) = &mut params {
            map.insert(
                "newName".to_string(),
                JsonValue::String(new_name.to_string()),
            );
        }
        Ok(self.alloc_request(
            "textDocument/rename",
            Some(uri.to_string()),
            Some(ver),
            params,
        ))
    }

    pub fn cancel_request(&mut self, id: i64) -> Result<JsonValue, EditorError> {
        let pending = self.in_flight.get_mut(&id).ok_or_else(|| {
            EditorError::ProtocolError(format!("cannot cancel unknown request id {id}"))
        })?;
        pending.cancelled = true;
        let mut params = BTreeMap::new();
        params.insert("id".to_string(), JsonValue::Integer(id));
        Ok(make_notification("$/cancelRequest", JsonValue::Object(params)))
    }

    pub fn begin_shutdown(&mut self) -> (i64, JsonValue) {
        self.shutdown_sent = true;
        self.alloc_request("shutdown", None, None, JsonValue::Null)
    }

    pub fn exit_notification(&self) -> JsonValue {
        make_notification("exit", JsonValue::Null)
    }

    pub fn handle_message(&mut self, msg: &JsonValue) -> Result<LspEvent, EditorError> {
        let obj = msg
            .as_object()
            .ok_or_else(|| EditorError::ProtocolError("LSP message must be a JSON object".into()))?;

        if let Some(method_val) = obj.get("method") {
            let method = method_val
                .as_str()
                .ok_or_else(|| EditorError::ProtocolError("method must be a string".into()))?
                .to_string();
            // Server notification (no non-null id)
            if !obj.contains_key("id") || matches!(obj.get("id"), Some(JsonValue::Null)) {
                let params = obj.get("params").cloned().unwrap_or(JsonValue::Null);
                return Ok(LspEvent::Notification { method, params });
            }
            return Err(EditorError::ProtocolError(format!(
                "unsupported server-to-client request '{method}'"
            )));
        }

        let id = obj
            .get("id")
            .and_then(JsonValue::as_i64)
            .ok_or_else(|| EditorError::ProtocolError("LSP response missing integer id".into()))?;
        let pending = self.in_flight.remove(&id).ok_or_else(|| {
            EditorError::ProtocolError(format!("unsolicited/wrong response id {id}"))
        })?;

        if pending.cancelled {
            return Ok(LspEvent::CancelledIgnored {
                id,
                method: pending.method,
            });
        }

        if let Some(err_val) = obj.get("error")
            && !matches!(err_val, JsonValue::Null) {
                let msg = err_val
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("unknown JSON-RPC error");
                return Err(EditorError::ProtocolError(format!(
                    "LSP error for {} (id={id}): {msg}",
                    pending.method
                )));
            }

        let result = obj.get("result").cloned().ok_or_else(|| {
            EditorError::ProtocolError(format!(
                "LSP response id={id} missing both 'result' and 'error'"
            ))
        })?;

        if let (Some(uri), Some(sent_ver)) = (&pending.doc_uri, pending.sent_doc_version)
            && let Some(cur_ver) = self.doc_versions.get(uri).copied()
                && cur_ver != sent_ver {
                    return Err(EditorError::ProtocolError(format!(
                        "stale response for {} (sent version {sent_ver}, current {cur_ver})",
                        pending.method
                    )));
                }

        if pending.method == "initialize" {
            if let Some(enc_str) = result
                .get("capabilities")
                .and_then(|c| c.get("positionEncoding"))
                .and_then(JsonValue::as_str)
            {
                self.encoding = PositionEncoding::from_wire(enc_str)?;
            }
            self.initialized = true;
        }

        Ok(LspEvent::Response {
            id,
            method: pending.method,
            result,
        })
    }

    pub fn resolve_definition_range(
        &self,
        buf: &TextBuffer,
        result: &JsonValue,
        expected_uri: &str,
        expected_version: i64,
    ) -> Result<(String, Range<usize>), EditorError> {
        let cur_ver = self.doc_versions.get(expected_uri).copied().ok_or_else(|| {
            EditorError::ProtocolError(format!("unopened document '{expected_uri}'"))
        })?;
        if cur_ver != expected_version {
            return Err(EditorError::ProtocolError(format!(
                "stale definition version {expected_version} != current {cur_ver}"
            )));
        }

        let loc = match result {
            JsonValue::Null => {
                return Err(EditorError::ProtocolError(
                    "empty definition result (null)".into(),
                ));
            }
            JsonValue::Array(arr) => arr.first().ok_or_else(|| {
                EditorError::ProtocolError("empty definition result array".into())
            })?,
            JsonValue::Object(_) => result,
            _ => {
                return Err(EditorError::ProtocolError(
                    "invalid definition result type".into(),
                ));
            }
        };

        let uri = loc
            .get("uri")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| EditorError::ProtocolError("definition Location missing uri".into()))?;
        let _decoded = decode_file_uri(uri)?;
        if uri != expected_uri {
            return Err(EditorError::ProtocolError(format!(
                "definition URI mismatch: got '{uri}', expected '{expected_uri}'"
            )));
        }

        let range_val = loc
            .get("range")
            .ok_or_else(|| EditorError::ProtocolError("definition Location missing range".into()))?;
        let range = LspRange::from_json(range_val)?;
        let start_byte = lsp_pos_to_buffer(buf, range.start, self.encoding)?;
        let end_byte = lsp_pos_to_buffer(buf, range.end, self.encoding)?;
        if start_byte > end_byte {
            return Err(EditorError::InvalidRange {
                start: start_byte,
                end: end_byte,
            });
        }
        Ok((uri.to_string(), start_byte..end_byte))
    }
}

fn make_notification(method: &str, params: JsonValue) -> JsonValue {
    let mut msg = BTreeMap::new();
    msg.insert("jsonrpc".to_string(), JsonValue::String("2.0".to_string()));
    msg.insert("method".to_string(), JsonValue::String(method.to_string()));
    msg.insert("params".to_string(), params);
    JsonValue::Object(msg)
}

fn text_doc_position_params(uri: &str, pos: LspPosition) -> JsonValue {
    let mut doc = BTreeMap::new();
    doc.insert("uri".to_string(), JsonValue::String(uri.to_string()));
    let mut params = BTreeMap::new();
    params.insert("textDocument".to_string(), JsonValue::Object(doc));
    params.insert("position".to_string(), pos.to_json());
    JsonValue::Object(params)
}
