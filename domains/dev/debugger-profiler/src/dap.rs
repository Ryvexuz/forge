//! Content-Length framed Debug Adapter Protocol (DAP) codec and request router.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapRequest {
    pub seq: u64,
    pub command: String,
    pub args: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapResponse {
    pub seq: u64,
    pub request_seq: u64,
    pub success: bool,
    pub command: String,
    pub body: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapEvent {
    pub seq: u64,
    pub event: String,
    pub body: String,
}

pub fn encode_dap_frame(json_payload: &str) -> Vec<u8> {
    let header = format!("Content-Length: {}\r\n\r\n", json_payload.len());
    let mut out = header.into_bytes();
    out.extend_from_slice(json_payload.as_bytes());
    out
}

pub fn decode_dap_frame(bytes: &[u8]) -> Result<(String, usize), String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "DAP frame not valid utf-8")?;
    let sep = text
        .find("\r\n\r\n")
        .ok_or("missing CRLFCRLF DAP header terminator")?;
    let header = &text[..sep];
    let mut len: Option<usize> = None;
    for line in header.split("\r\n") {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("content-length:") {
            len = Some(
                rest.trim()
                    .parse::<usize>()
                    .map_err(|_| "invalid Content-Length")?,
            );
        }
    }
    let content_len = len.ok_or("missing Content-Length header")?;
    let body_start = sep + 4;
    let body_end = body_start + content_len;
    if bytes.len() < body_end {
        return Err(format!(
            "truncated DAP payload: need {body_end} bytes, got {}",
            bytes.len()
        ));
    }
    let payload = std::str::from_utf8(&bytes[body_start..body_end])
        .map_err(|_| "DAP payload not valid utf-8")?
        .to_string();
    Ok((payload, body_end))
}

/// Parses a flat JSON object request (`{"seq":1,"type":"request","command":"...","arguments":{...}}`).
pub fn parse_dap_request_json(json: &str) -> Result<DapRequest, String> {
    let seq = extract_json_u64(json, "seq").ok_or("missing seq")?;
    let command = extract_json_string(json, "command").ok_or("missing command")?;
    let mut args = Vec::new();
    for key in ["file", "line", "threadId", "expression", "target"] {
        if let Some(v) = extract_json_string(json, key) {
            args.push((key.to_string(), v));
        } else if let Some(n) = extract_json_u64(json, key) {
            args.push((key.to_string(), n.to_string()));
        }
    }
    Ok(DapRequest { seq, command, args })
}

pub fn format_dap_response(resp: &DapResponse) -> String {
    let msg_part = match &resp.message {
        Some(m) => format!(r#","message":"{}""#, escape_json(m)),
        None => String::new(),
    };
    format!(
        r#"{{"seq":{},"type":"response","request_seq":{},"success":{},"command":"{}","body":{}{}}}"#,
        resp.seq,
        resp.request_seq,
        resp.success,
        escape_json(&resp.command),
        resp.body,
        msg_part
    )
}

pub fn format_dap_event(ev: &DapEvent) -> String {
    format!(
        r#"{{"seq":{},"type":"event","event":"{}","body":{}}}"#,
        ev.seq,
        escape_json(&ev.event),
        ev.body
    )
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let pat = format!(r#""{key}""#);
    let pos = json.find(&pat)?;
    let after = json[pos + pat.len()..].trim_start();
    let after_colon = after.strip_prefix(':')?.trim_start();
    let inner = after_colon.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn extract_json_u64(json: &str, key: &str) -> Option<u64> {
    let pat = format!(r#""{key}""#);
    let pos = json.find(&pat)?;
    let after = json[pos + pat.len()..].trim_start();
    let after_colon = after.strip_prefix(':')?.trim_start();
    let digits: String = after_colon
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

pub fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}
