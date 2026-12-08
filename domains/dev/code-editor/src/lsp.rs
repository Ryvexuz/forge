use crate::error::EditorError;
use crate::json::JsonValue;

#[derive(Debug, Clone)]
pub struct LspWireDecoder {
    header_bytes_max: usize,
    message_bytes_max: usize,
    buf: Vec<u8>,
    expected_len: Option<usize>,
}

impl LspWireDecoder {
    pub fn new(header_bytes_max: usize, message_bytes_max: usize) -> Self {
        Self {
            header_bytes_max,
            message_bytes_max,
            buf: Vec::new(),
            expected_len: None,
        }
    }

    pub fn feed_raw(&mut self, data: &[u8]) -> Result<Vec<Vec<u8>>, EditorError> {
        self.buf.extend_from_slice(data);
        let mut frames = Vec::new();

        loop {
            if self.expected_len.is_none() {
                if let Some(hdr_end) = find_header_end(&self.buf) {
                    if hdr_end > self.header_bytes_max {
                        return Err(EditorError::LspFramingError(format!(
                            "LSP header size {hdr_end} exceeds limit {}",
                            self.header_bytes_max
                        )));
                    }
                    let header_bytes = &self.buf[..hdr_end];
                    let content_len = parse_headers(header_bytes, self.message_bytes_max)?;
                    self.buf.drain(..hdr_end + 4);
                    self.expected_len = Some(content_len);
                } else {
                    if self.buf.len() > self.header_bytes_max {
                        return Err(EditorError::LspFramingError(format!(
                            "unterminated LSP header exceeds limit {}",
                            self.header_bytes_max
                        )));
                    }
                    break;
                }
            }

            if let Some(len) = self.expected_len {
                if self.buf.len() < len {
                    break;
                }
                let body: Vec<u8> = self.buf.drain(..len).collect();
                if std::str::from_utf8(&body).is_err() {
                    return Err(EditorError::LspFramingError(
                        "LSP body is not valid UTF-8".to_string(),
                    ));
                }
                self.expected_len = None;
                frames.push(body);
            }
        }

        Ok(frames)
    }

    pub fn feed_json(
        &mut self,
        data: &[u8],
        max_depth: usize,
    ) -> Result<Vec<JsonValue>, EditorError> {
        let raw_frames = self.feed_raw(data)?;
        let mut out = Vec::with_capacity(raw_frames.len());
        for frame in raw_frames {
            let text = std::str::from_utf8(&frame).map_err(|_| {
                EditorError::LspFramingError("LSP body is not valid UTF-8".to_string())
            })?;
            out.push(JsonValue::parse(text, self.message_bytes_max, max_depth)?);
        }
        Ok(out)
    }

    pub fn finish(&self) -> Result<(), EditorError> {
        if self.expected_len.is_some() || !self.buf.is_empty() {
            return Err(EditorError::LspFramingError(
                "truncated LSP frame at EOF".to_string(),
            ));
        }
        Ok(())
    }

    pub fn has_pending_bytes(&self) -> bool {
        self.expected_len.is_some() || !self.buf.is_empty()
    }
}

pub fn encode_lsp_message(val: &JsonValue) -> Result<Vec<u8>, EditorError> {
    let body = val.to_json_string()?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut out = Vec::with_capacity(header.len() + body.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(body.as_bytes());
    Ok(out)
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_headers(header_bytes: &[u8], message_bytes_max: usize) -> Result<usize, EditorError> {
    let header_str = std::str::from_utf8(header_bytes).map_err(|_| {
        EditorError::LspFramingError("LSP header is not valid UTF-8".to_string())
    })?;

    let mut content_length: Option<usize> = None;
    for raw_line in header_str.split("\r\n") {
        if raw_line.is_empty() {
            continue;
        }
        if raw_line.contains('\n') || raw_line.contains('\r') {
            return Err(EditorError::LspFramingError(
                "invalid line ending in LSP header".to_string(),
            ));
        }
        let (name, value) = raw_line.split_once(':').ok_or_else(|| {
            EditorError::LspFramingError(format!("malformed LSP header line '{raw_line}'"))
        })?;
        let name_lower = name.trim().to_ascii_lowercase();
        let val_trimmed = value.trim();
        match name_lower.as_str() {
            "content-length" => {
                if content_length.is_some() {
                    return Err(EditorError::LspFramingError(
                        "duplicate Content-Length header".to_string(),
                    ));
                }
                if val_trimmed.is_empty() || !val_trimmed.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(EditorError::LspFramingError(format!(
                        "invalid Content-Length value '{val_trimmed}'"
                    )));
                }
                let parsed = val_trimmed.parse::<usize>().map_err(|_| {
                    EditorError::LspFramingError(format!(
                        "Content-Length overflow '{val_trimmed}'"
                    ))
                })?;
                if parsed == 0 {
                    return Err(EditorError::LspFramingError(
                        "Content-Length cannot be zero".to_string(),
                    ));
                }
                if parsed > message_bytes_max {
                    return Err(EditorError::LspFramingError(format!(
                        "Content-Length {parsed} exceeds message_bytes limit {message_bytes_max}"
                    )));
                }
                content_length = Some(parsed);
            }
            "content-type" => {
                if val_trimmed.is_empty() {
                    return Err(EditorError::LspFramingError(
                        "empty Content-Type header".to_string(),
                    ));
                }
            }
            other => {
                return Err(EditorError::LspFramingError(format!(
                    "unsupported LSP header '{other}'"
                )));
            }
        }
    }

    content_length.ok_or_else(|| {
        EditorError::LspFramingError("missing Content-Length header".to_string())
    })
}
