//! Minimal safe pure-`std` HTTP/1.1 JSON client and RFC 4648 base64 codec for asset-generation adapters.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv6Addr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::asset_gen::types::AssetGenError;
use crate::json::{JsonValue, parse_json, to_json_canonical};

/// Default timeout for lightweight health checks, in milliseconds.
pub const DEFAULT_HEALTH_TIMEOUT_MS: u64 = 2_000;

/// Default timeout for generation and job operations, in milliseconds.
pub const DEFAULT_OP_TIMEOUT_MS: u64 = 10_000;

/// Default upper bound on HTTP response body size (32 MiB).
pub const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_CHUNK_LINE_BYTES: usize = 4 * 1024;
const MAX_TRAILER_BYTES: usize = 16 * 1024;
const READ_BUF_BYTES: usize = 8 * 1024;
const ERROR_SNIPPET_BYTES: usize = 512;

const BASE64_TABLE: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Parsed `http://` URL components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpUrl {
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl HttpUrl {
    /// Parses an `http://host[:port][/path[?query]]` URL without panicking.
    ///
    /// IPv6 literals must be bracketed (e.g. `http://[::1]:8188/prompt`).
    /// The returned `host` stores IPv6 addresses without brackets, `port` defaults to `80`,
    /// and empty paths default to `"/"`.
    pub fn parse(url: &str, provider_id: Option<&str>) -> Result<Self, AssetGenError> {
        if url.is_empty() {
            return Err(invalid_url(provider_id, "URL must not be empty"));
        }
        if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(invalid_url(
                provider_id,
                "URL must not contain whitespace or control characters",
            ));
        }

        let scheme_prefix = "http://";
        if url.len() < scheme_prefix.len()
            || !url.is_char_boundary(scheme_prefix.len())
            || !url[..scheme_prefix.len()].eq_ignore_ascii_case(scheme_prefix)
        {
            return Err(invalid_url(
                provider_id,
                "only http:// URLs are supported",
            ));
        }

        let rest = &url[scheme_prefix.len()..];
        let sep_idx = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..sep_idx];
        let raw_tail = &rest[sep_idx..];

        if authority.is_empty() {
            return Err(invalid_url(provider_id, "URL host must not be empty"));
        }
        if authority.contains('@') {
            return Err(invalid_url(
                provider_id,
                "URL userinfo (@) is not supported",
            ));
        }
        if authority.contains('\\') {
            return Err(invalid_url(
                provider_id,
                "URL authority must not contain backslashes",
            ));
        }

        let (host, port) = if authority.starts_with('[') {
            let Some(close_idx) = authority.find(']') else {
                return Err(invalid_url(
                    provider_id,
                    "unterminated IPv6 literal in URL host",
                ));
            };
            let ipv6_str = &authority[1..close_idx];
            if ipv6_str.is_empty() || ipv6_str.parse::<Ipv6Addr>().is_err() {
                return Err(invalid_url(
                    provider_id,
                    format!("invalid IPv6 literal '{ipv6_str}' in URL"),
                ));
            }
            let after = &authority[close_idx + 1..];
            let port = if after.is_empty() {
                80
            } else if let Some(port_str) = after.strip_prefix(':') {
                parse_port(port_str, provider_id)?
            } else {
                return Err(invalid_url(
                    provider_id,
                    "unexpected trailing characters after IPv6 literal",
                ));
            };
            (ipv6_str.to_owned(), port)
        } else if let Some((host_str, port_str)) = authority.split_once(':') {
            if port_str.contains(':') {
                return Err(invalid_url(
                    provider_id,
                    "IPv6 literals must be enclosed in square brackets",
                ));
            }
            if host_str.is_empty() {
                return Err(invalid_url(provider_id, "URL host must not be empty"));
            }
            let port = parse_port(port_str, provider_id)?;
            (host_str.to_owned(), port)
        } else {
            if authority.contains(['[', ']']) {
                return Err(invalid_url(provider_id, "malformed brackets in URL host"));
            }
            (authority.to_owned(), 80)
        };

        let tail_no_fragment = match raw_tail.split_once('#') {
            Some((before, _)) => before,
            None => raw_tail,
        };
        let path = if tail_no_fragment.is_empty() {
            "/".to_owned()
        } else if tail_no_fragment.starts_with('?') {
            format!("/{tail_no_fragment}")
        } else {
            tail_no_fragment.to_owned()
        };

        Ok(Self { host, port, path })
    }

    /// Formats the HTTP/1.1 `Host` header value, bracketing IPv6 hosts and omitting default port `80`.
    pub fn host_header(&self) -> String {
        let host_part = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == 80 {
            host_part
        } else {
            format!("{host_part}:{}", self.port)
        }
    }
}

/// Timeout and payload size configuration for [`HttpClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpClientConfig {
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub max_response_bytes: usize,
}

impl Default for HttpClientConfig {
    fn default() -> Self {
        let timeout = Duration::from_millis(DEFAULT_OP_TIMEOUT_MS);
        Self {
            connect_timeout: timeout,
            read_timeout: timeout,
            write_timeout: timeout,
            max_response_bytes: MAX_RESPONSE_BYTES,
        }
    }
}

impl HttpClientConfig {
    /// Creates a config with connect, read, and write timeouts set to `timeout_ms` (clamped to `>= 1` ms).
    pub fn with_timeout_ms(timeout_ms: u64) -> Self {
        let timeout = Duration::from_millis(timeout_ms.max(1));
        Self {
            connect_timeout: timeout,
            read_timeout: timeout,
            write_timeout: timeout,
            max_response_bytes: MAX_RESPONSE_BYTES,
        }
    }
}

/// Decoded HTTP/1.1 response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status_code: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Interprets the response body as UTF-8 text.
    pub fn text(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.body)
    }

    /// Parses the response body as RFC 8259 JSON.
    pub fn json(&self, provider_id: Option<&str>) -> Result<JsonValue, AssetGenError> {
        let text = self.text().map_err(|err| {
            AssetGenError::backend_failure(
                provider_id,
                "invalid_utf8",
                format!("HTTP response body is not valid UTF-8: {err}"),
                false,
            )
        })?;
        parse_json(text).map_err(|err| {
            AssetGenError::backend_failure(
                provider_id,
                "invalid_json",
                format!("HTTP response body is not valid JSON: {err}"),
                false,
            )
        })
    }
}

/// Supported HTTP/1.1 request methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Delete,
}

impl HttpMethod {
    /// Returns the uppercase HTTP method token.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Delete => "DELETE",
        }
    }
}

/// Minimal synchronous HTTP/1.1 client built strictly on `std::net::TcpStream`.
#[derive(Debug, Clone)]
pub struct HttpClient {
    config: HttpClientConfig,
}

impl HttpClient {
    /// Creates a new client with the provided configuration.
    pub fn new(config: HttpClientConfig) -> Self {
        Self { config }
    }

    /// Creates a new client with connect/read/write timeouts set to `timeout_ms` (clamped to `>= 1` ms).
    pub fn with_timeout_ms(timeout_ms: u64) -> Self {
        Self::new(HttpClientConfig::with_timeout_ms(timeout_ms))
    }

    /// Sends an HTTP/1.1 request and returns the bounded response.
    pub fn request(
        &self,
        method: HttpMethod,
        url: &str,
        json_body: Option<&JsonValue>,
        provider_id: Option<&str>,
    ) -> Result<HttpResponse, AssetGenError> {
        let parsed = HttpUrl::parse(url, provider_id)?;
        let payload = match json_body {
            Some(body) => {
                let encoded = to_json_canonical(body).map_err(|err| {
                    invalid_url(
                        provider_id,
                        format!("failed to serialize JSON request body: {err}"),
                    )
                })?;
                Some(encoded.into_bytes())
            }
            None => None,
        };

        let mut stream = self.connect(&parsed, provider_id)?;
        write_request(&mut stream, method, &parsed, payload.as_deref(), provider_id)?;
        read_response(stream, self.config.max_response_bytes, provider_id)
    }

    /// Sends an HTTP `GET` request.
    pub fn get(&self, url: &str, provider_id: Option<&str>) -> Result<HttpResponse, AssetGenError> {
        self.request(HttpMethod::Get, url, None, provider_id)
    }

    /// Sends an HTTP `POST` request with a JSON body.
    pub fn post_json(
        &self,
        url: &str,
        body: &JsonValue,
        provider_id: Option<&str>,
    ) -> Result<HttpResponse, AssetGenError> {
        self.request(HttpMethod::Post, url, Some(body), provider_id)
    }

    /// Sends an HTTP `DELETE` request.
    pub fn delete(
        &self,
        url: &str,
        provider_id: Option<&str>,
    ) -> Result<HttpResponse, AssetGenError> {
        self.request(HttpMethod::Delete, url, None, provider_id)
    }

    /// Sends an HTTP `GET` request, verifies a 2xx status, and parses the JSON body.
    pub fn get_json(
        &self,
        url: &str,
        provider_id: Option<&str>,
    ) -> Result<JsonValue, AssetGenError> {
        let response = self.get(url, provider_id)?;
        expect_ok_json(&response, provider_id)
    }

    /// Sends an HTTP `POST` request with a JSON body, verifies a 2xx status, and parses the JSON body.
    pub fn post_json_expect_ok(
        &self,
        url: &str,
        body: &JsonValue,
        provider_id: Option<&str>,
    ) -> Result<JsonValue, AssetGenError> {
        let response = self.post_json(url, body, provider_id)?;
        expect_ok_json(&response, provider_id)
    }

    /// Sends an HTTP `DELETE` request, verifies a 2xx status, and parses the JSON body.
    pub fn delete_json_expect_ok(
        &self,
        url: &str,
        provider_id: Option<&str>,
    ) -> Result<JsonValue, AssetGenError> {
        let response = self.delete(url, provider_id)?;
        expect_ok_json(&response, provider_id)
    }

    fn connect(&self, parsed: &HttpUrl, provider_id: Option<&str>) -> Result<TcpStream, AssetGenError> {
        let addrs = (parsed.host.as_str(), parsed.port)
            .to_socket_addrs()
            .map_err(|err| {
                map_io_error(
                    &err,
                    provider_id,
                    &format!("failed to resolve {}:{}", parsed.host, parsed.port),
                )
            })?;

        let connect_timeout = non_zero_timeout(self.config.connect_timeout);
        let mut last_err: Option<io::Error> = None;

        for addr in addrs {
            match TcpStream::connect_timeout(&addr, connect_timeout) {
                Ok(stream) => {
                    stream
                        .set_read_timeout(Some(non_zero_timeout(self.config.read_timeout)))
                        .map_err(|err| {
                            map_io_error(&err, provider_id, "failed to configure read timeout")
                        })?;
                    stream
                        .set_write_timeout(Some(non_zero_timeout(self.config.write_timeout)))
                        .map_err(|err| {
                            map_io_error(&err, provider_id, "failed to configure write timeout")
                        })?;
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }

        match last_err {
            Some(err) => Err(map_io_error(
                &err,
                provider_id,
                &format!("failed to connect to {}:{}", parsed.host, parsed.port),
            )),
            None => Err(AssetGenError::offline(
                provider_id,
                format!("no socket addresses resolved for {}:{}", parsed.host, parsed.port),
            )),
        }
    }
}

/// Joins a base URL and a relative path with normalized slashes.
pub fn join_url(base_url: &str, path: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if path.is_empty() {
        return base.to_owned();
    }
    if path.starts_with('?') {
        return format!("{base}{path}");
    }
    let trimmed = path.trim_start_matches('/');
    format!("{base}/{trimmed}")
}

/// Percent-encodes a query component value according to RFC 3986 unreserved characters.
pub fn percent_encode_query(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    out
}

/// Encodes `input` using standard RFC 4648 base64 with `=` padding.
pub fn base64_encode(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let out_len = input.len().div_ceil(3).saturating_mul(4);
    let mut out = String::with_capacity(out_len);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(char::from(BASE64_TABLE[((triple >> 18) & 0x3F) as usize]));
        out.push(char::from(BASE64_TABLE[((triple >> 12) & 0x3F) as usize]));
        if chunk.len() > 1 {
            out.push(char::from(BASE64_TABLE[((triple >> 6) & 0x3F) as usize]));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(BASE64_TABLE[(triple & 0x3F) as usize]));
        } else {
            out.push('=');
        }
    }
    out
}

/// Decodes standard RFC 4648 base64, ignoring ASCII whitespace and rejecting invalid inputs cleanly.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut filtered = Vec::with_capacity(input.len());
    for byte in input.bytes() {
        if !byte.is_ascii_whitespace() {
            filtered.push(byte);
        }
    }
    if filtered.is_empty() {
        return Ok(Vec::new());
    }
    if filtered.len() % 4 != 0 {
        return Err(format!(
            "invalid base64 length {}: must be a multiple of 4",
            filtered.len()
        ));
    }

    let mut out = Vec::with_capacity((filtered.len() / 4) * 3);
    let last_chunk_start = filtered.len() - 4;

    for (chunk_idx, chunk) in filtered.as_chunks::<4>().0.iter().enumerate() {
        let is_last = chunk_idx * 4 == last_chunk_start;
        let p2 = chunk[2] == b'=';
        let p3 = chunk[3] == b'=';

        if chunk[0] == b'=' || chunk[1] == b'=' {
            return Err("invalid base64 padding position".to_owned());
        }
        if (p2 || p3) && !is_last {
            return Err("base64 padding is only valid in the final quantum".to_owned());
        }
        if p2 && !p3 {
            return Err("invalid base64 padding sequence".to_owned());
        }

        let v0 = decode_b64_char(chunk[0])?;
        let v1 = decode_b64_char(chunk[1])?;

        if p2 && p3 {
            if (v1 & 0x0F) != 0 {
                return Err("non-canonical base64 padding bits".to_owned());
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if p3 {
            let v2 = decode_b64_char(chunk[2])?;
            if (v2 & 0x03) != 0 {
                return Err("non-canonical base64 padding bits".to_owned());
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        } else {
            let v2 = decode_b64_char(chunk[2])?;
            let v3 = decode_b64_char(chunk[3])?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        }
    }

    Ok(out)
}

/// Maps a `std::io::Error` into an [`AssetGenError`] classified as offline or retryable transport.
pub fn map_io_error(
    err: &io::Error,
    provider_id: Option<&str>,
    context: &str,
) -> AssetGenError {
    let message = format!("{context}: {err}");
    match err.kind() {
        io::ErrorKind::ConnectionRefused
        | io::ErrorKind::NotFound
        | io::ErrorKind::AddrNotAvailable
        | io::ErrorKind::NetworkUnreachable
        | io::ErrorKind::HostUnreachable => AssetGenError::offline(provider_id, message),
        // TimedOut, WouldBlock, Interrupted, ConnectionReset, BrokenPipe, UnexpectedEof,
        // and any other I/O error map to retryable transport failures.
        _ => AssetGenError::transport(provider_id, message),
    }
}

fn decode_b64_char(byte: u8) -> Result<u8, String> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(format!("invalid base64 byte 0x{byte:02X}")),
    }
}

fn invalid_url(provider_id: Option<&str>, message: impl Into<String>) -> AssetGenError {
    let mut err = AssetGenError::invalid_request(message);
    err.provider_id = provider_id.map(str::to_owned);
    err
}

fn parse_port(port_str: &str, provider_id: Option<&str>) -> Result<u16, AssetGenError> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_url(
            provider_id,
            format!("invalid port '{port_str}' in URL"),
        ));
    }
    let port = port_str
        .parse::<u16>()
        .map_err(|_| invalid_url(provider_id, format!("port '{port_str}' out of range")))?;
    if port == 0 {
        return Err(invalid_url(provider_id, "URL port must not be zero"));
    }
    Ok(port)
}

fn non_zero_timeout(duration: Duration) -> Duration {
    if duration.is_zero() {
        Duration::from_millis(1)
    } else {
        duration
    }
}

fn expect_ok_json(
    response: &HttpResponse,
    provider_id: Option<&str>,
) -> Result<JsonValue, AssetGenError> {
    if !(200..300).contains(&response.status_code) {
        let snippet = truncate_snippet(&response.body);
        let message = if snippet.is_empty() {
            format!("HTTP request failed with status {}", response.status_code)
        } else {
            format!(
                "HTTP request failed with status {}: {snippet}",
                response.status_code
            )
        };
        let retryable = response.status_code == 429 || response.status_code >= 500;
        return Err(AssetGenError::backend_failure(
            provider_id,
            format!("http_{}", response.status_code),
            message,
            retryable,
        ));
    }
    response.json(provider_id)
}

fn truncate_snippet(bytes: &[u8]) -> String {
    let slice = if bytes.len() > ERROR_SNIPPET_BYTES {
        &bytes[..ERROR_SNIPPET_BYTES]
    } else {
        bytes
    };
    let text = String::from_utf8_lossy(slice);
    let trimmed = text.trim();
    if bytes.len() > ERROR_SNIPPET_BYTES {
        format!("{trimmed}...")
    } else {
        trimmed.to_owned()
    }
}

fn write_request(
    stream: &mut TcpStream,
    method: HttpMethod,
    url: &HttpUrl,
    body: Option<&[u8]>,
    provider_id: Option<&str>,
) -> Result<(), AssetGenError> {
    let mut header = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAccept: application/json\r\n",
        method.as_str(),
        url.path,
        url.host_header()
    );
    if let Some(payload) = body {
        header.push_str("Content-Type: application/json\r\n");
        header.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    } else if matches!(method, HttpMethod::Post) {
        header.push_str("Content-Length: 0\r\n");
    }
    header.push_str("\r\n");

    stream
        .write_all(header.as_bytes())
        .map_err(|err| map_io_error(&err, provider_id, "failed to write HTTP request headers"))?;
    if let Some(payload) = body {
        stream
            .write_all(payload)
            .map_err(|err| map_io_error(&err, provider_id, "failed to write HTTP request body"))?;
    }
    stream
        .flush()
        .map_err(|err| map_io_error(&err, provider_id, "failed to flush HTTP request"))?;
    Ok(())
}

fn read_response(
    stream: TcpStream,
    max_response_bytes: usize,
    provider_id: Option<&str>,
) -> Result<HttpResponse, AssetGenError> {
    let mut reader = BufReader::with_capacity(READ_BUF_BYTES, stream);
    let mut total_header_bytes = 0usize;

    let Some(status_line) =
        read_line_bounded(&mut reader, MAX_HEADER_BYTES, provider_id, "status line")?
    else {
        return Err(AssetGenError::transport(
            provider_id,
            "connection closed before HTTP status line was received",
        ));
    };
    total_header_bytes = total_header_bytes.saturating_add(status_line.raw_len);
    let status_code = parse_status_code(&status_line.text, provider_id)?;

    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    let mut content_length: Option<usize> = None;

    loop {
        let remaining = MAX_HEADER_BYTES.saturating_sub(total_header_bytes);
        if remaining == 0 {
            return Err(AssetGenError::transport(
                provider_id,
                "HTTP response headers exceed maximum allowed size",
            ));
        }
        let Some(line) =
            read_line_bounded(&mut reader, remaining, provider_id, "response headers")?
        else {
            return Err(AssetGenError::transport(
                provider_id,
                "unexpected EOF while reading HTTP response headers",
            ));
        };
        total_header_bytes = total_header_bytes.saturating_add(line.raw_len);
        if line.text.is_empty() {
            break;
        }
        let (name, value) = parse_header_line(&line.text, provider_id)?;
        if name == "content-length" {
            let parsed_len = value.parse::<usize>().map_err(|_| {
                AssetGenError::transport(
                    provider_id,
                    format!("invalid Content-Length header value '{value}'"),
                )
            })?;
            if let Some(prev) = content_length
                && prev != parsed_len
            {
                return Err(AssetGenError::transport(
                    provider_id,
                    "conflicting duplicate Content-Length headers",
                ));
            }
            content_length = Some(parsed_len);
        }
        headers
            .entry(name)
            .and_modify(|existing| {
                existing.push_str(", ");
                existing.push_str(&value);
            })
            .or_insert(value);
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|te| {
            te.split(',')
                .next_back()
                .is_some_and(|last| last.trim().eq_ignore_ascii_case("chunked"))
        });

    let body = if matches!(status_code, 100..200 | 204 | 304) {
        Vec::new()
    } else if is_chunked {
        read_chunked_body(&mut reader, max_response_bytes, provider_id)?
    } else if let Some(len) = content_length {
        read_exact_bounded(&mut reader, len, max_response_bytes, provider_id)?
    } else {
        read_to_eof_bounded(&mut reader, max_response_bytes, provider_id)?
    };

    Ok(HttpResponse {
        status_code,
        headers,
        body,
    })
}

struct LineRead {
    text: String,
    raw_len: usize,
}

fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    provider_id: Option<&str>,
    context: &str,
) -> Result<Option<LineRead>, AssetGenError> {
    let mut raw = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(map_io_error(
                    &err,
                    provider_id,
                    &format!("failed to read HTTP {context}"),
                ));
            }
        };
        if available.is_empty() {
            if raw.is_empty() {
                return Ok(None);
            }
            return Err(AssetGenError::transport(
                provider_id,
                format!("unexpected EOF while reading HTTP {context}"),
            ));
        }

        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if raw.len().saturating_add(take) > max_bytes {
                return Err(AssetGenError::transport(
                    provider_id,
                    format!("HTTP {context} exceeded {max_bytes} bytes"),
                ));
            }
            raw.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }

        let avail_len = available.len();
        if raw.len().saturating_add(avail_len) > max_bytes {
            return Err(AssetGenError::transport(
                provider_id,
                format!("HTTP {context} exceeded {max_bytes} bytes"),
            ));
        }
        raw.extend_from_slice(available);
        reader.consume(avail_len);
    }

    let raw_len = raw.len();
    if raw.last() == Some(&b'\n') {
        raw.pop();
    }
    if raw.last() == Some(&b'\r') {
        raw.pop();
    }
    if raw.contains(&b'\r') {
        return Err(AssetGenError::transport(
            provider_id,
            format!("invalid bare CR byte in HTTP {context}"),
        ));
    }
    let text = String::from_utf8(raw).map_err(|err| {
        AssetGenError::transport(
            provider_id,
            format!("HTTP {context} is not valid UTF-8: {err}"),
        )
    })?;
    Ok(Some(LineRead { text, raw_len }))
}

fn parse_status_code(line: &str, provider_id: Option<&str>) -> Result<u16, AssetGenError> {
    let Some((version, rest)) = line.split_once(' ') else {
        return Err(AssetGenError::transport(
            provider_id,
            format!("malformed HTTP status line '{line}'"),
        ));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(AssetGenError::transport(
            provider_id,
            format!("unsupported HTTP version '{version}'"),
        ));
    }
    let code_str = rest.split_once(' ').map_or(rest, |(code, _)| code);
    if code_str.len() != 3 || !code_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AssetGenError::transport(
            provider_id,
            format!("invalid HTTP status code '{code_str}'"),
        ));
    }
    let code = code_str.parse::<u16>().map_err(|_| {
        AssetGenError::transport(
            provider_id,
            format!("invalid HTTP status code '{code_str}'"),
        )
    })?;
    if !(100..=599).contains(&code) {
        return Err(AssetGenError::transport(
            provider_id,
            format!("HTTP status code {code} out of range"),
        ));
    }
    Ok(code)
}

fn parse_header_line(line: &str, provider_id: Option<&str>) -> Result<(String, String), AssetGenError> {
    let Some((raw_name, raw_value)) = line.split_once(':') else {
        return Err(AssetGenError::transport(
            provider_id,
            format!("malformed HTTP header line '{line}'"),
        ));
    };
    if raw_name.is_empty()
        || raw_name
            .bytes()
            .any(|b| b <= 0x20 || b >= 0x7F)
    {
        return Err(AssetGenError::transport(
            provider_id,
            format!("invalid HTTP header name '{raw_name}'"),
        ));
    }
    Ok((raw_name.to_ascii_lowercase(), raw_value.trim().to_owned()))
}

fn read_exact_bounded<R: Read>(
    reader: &mut R,
    len: usize,
    max_response_bytes: usize,
    provider_id: Option<&str>,
) -> Result<Vec<u8>, AssetGenError> {
    if len > max_response_bytes {
        return Err(AssetGenError::transport(
            provider_id,
            format!(
                "HTTP response body length ({len} bytes) exceeds max_response_bytes ({max_response_bytes})"
            ),
        ));
    }
    let mut body = Vec::new();
    let mut remaining = len;
    let mut scratch = [0u8; READ_BUF_BYTES];

    while remaining > 0 {
        let to_read = remaining.min(scratch.len());
        match reader.read(&mut scratch[..to_read]) {
            Ok(0) => {
                return Err(AssetGenError::transport(
                    provider_id,
                    format!(
                        "unexpected EOF while reading HTTP response body (expected {len} bytes, got {})",
                        body.len()
                    ),
                ));
            }
            Ok(n) => {
                body.extend_from_slice(&scratch[..n]);
                remaining -= n;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(map_io_error(
                    &err,
                    provider_id,
                    "failed to read HTTP response body",
                ));
            }
        }
    }
    Ok(body)
}

fn read_to_eof_bounded<R: Read>(
    reader: &mut R,
    max_response_bytes: usize,
    provider_id: Option<&str>,
) -> Result<Vec<u8>, AssetGenError> {
    let mut body = Vec::new();
    let mut scratch = [0u8; READ_BUF_BYTES];

    loop {
        match reader.read(&mut scratch) {
            Ok(0) => break,
            Ok(n) => {
                let next_len = body.len().checked_add(n).ok_or_else(|| {
                    AssetGenError::transport(
                        provider_id,
                        "HTTP response body size overflowed usize",
                    )
                })?;
                if next_len > max_response_bytes {
                    return Err(AssetGenError::transport(
                        provider_id,
                        format!(
                            "HTTP response body exceeds max_response_bytes ({max_response_bytes})"
                        ),
                    ));
                }
                body.extend_from_slice(&scratch[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(map_io_error(
                    &err,
                    provider_id,
                    "failed to read HTTP response body",
                ));
            }
        }
    }
    Ok(body)
}

fn read_chunked_body<R: BufRead>(
    reader: &mut R,
    max_response_bytes: usize,
    provider_id: Option<&str>,
) -> Result<Vec<u8>, AssetGenError> {
    let mut body = Vec::new();
    let mut scratch = [0u8; READ_BUF_BYTES];

    loop {
        let Some(size_line) = read_line_bounded(
            reader,
            MAX_CHUNK_LINE_BYTES,
            provider_id,
            "chunk size line",
        )?
        else {
            return Err(AssetGenError::transport(
                provider_id,
                "unexpected EOF while reading HTTP chunk size",
            ));
        };

        let size_token = size_line
            .text
            .split_once(';')
            .map_or(size_line.text.as_str(), |(size, _)| size)
            .trim();
        if size_token.is_empty() || !size_token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(AssetGenError::transport(
                provider_id,
                format!("invalid HTTP chunk size '{size_token}'"),
            ));
        }
        let chunk_size = usize::from_str_radix(size_token, 16).map_err(|_| {
            AssetGenError::transport(
                provider_id,
                format!("HTTP chunk size '{size_token}' out of range"),
            )
        })?;

        if chunk_size == 0 {
            let mut trailer_bytes = 0usize;
            loop {
                let remaining = MAX_TRAILER_BYTES.saturating_sub(trailer_bytes);
                if remaining == 0 {
                    return Err(AssetGenError::transport(
                        provider_id,
                        "HTTP chunked trailers exceed maximum allowed size",
                    ));
                }
                let Some(trailer) =
                    read_line_bounded(reader, remaining, provider_id, "chunk trailers")?
                else {
                    return Err(AssetGenError::transport(
                        provider_id,
                        "unexpected EOF while reading HTTP chunk trailers",
                    ));
                };
                trailer_bytes = trailer_bytes.saturating_add(trailer.raw_len);
                if trailer.text.is_empty() {
                    break;
                }
            }
            break;
        }

        let next_len = body.len().checked_add(chunk_size).ok_or_else(|| {
            AssetGenError::transport(
                provider_id,
                "HTTP chunked response body size overflowed usize",
            )
        })?;
        if next_len > max_response_bytes {
            return Err(AssetGenError::transport(
                provider_id,
                format!(
                    "HTTP chunked response body exceeds max_response_bytes ({max_response_bytes})"
                ),
            ));
        }

        let mut remaining = chunk_size;
        while remaining > 0 {
            let to_read = remaining.min(scratch.len());
            match reader.read(&mut scratch[..to_read]) {
                Ok(0) => {
                    return Err(AssetGenError::transport(
                        provider_id,
                        "unexpected EOF inside HTTP chunk payload",
                    ));
                }
                Ok(n) => {
                    body.extend_from_slice(&scratch[..n]);
                    remaining -= n;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(map_io_error(
                        &err,
                        provider_id,
                        "failed to read HTTP chunk payload",
                    ));
                }
            }
        }

        let Some(end_line) = read_line_bounded(reader, 2, provider_id, "chunk terminator")? else {
            return Err(AssetGenError::transport(
                provider_id,
                "unexpected EOF waiting for HTTP chunk terminator",
            ));
        };
        if !end_line.text.is_empty() {
            return Err(AssetGenError::transport(
                provider_id,
                "expected CRLF after HTTP chunk payload",
            ));
        }
    }

    Ok(body)
}
