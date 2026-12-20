//! Recent-items (MRU) list with pinning, OS-agnostic key normalization, and v1 text persistence.
//!
//! All ordering is deterministic across platforms: pinned entries appear first in pin order and
//! do not count toward eviction; unpinned entries follow in MRU order (with ties on timestamp
//! broken by normalized key when inserting an unpinned entry). No filesystem access, system clock,
//! or `unsafe` code is used.

use core::fmt;
use std::collections::BTreeSet;

/// Minimum allowed capacity for unpinned entries in an [`MruList`].
pub const MIN_CAPACITY: usize = 1;
/// Maximum allowed capacity for unpinned entries in an [`MruList`].
pub const MAX_CAPACITY: usize = 1000;
/// Maximum allowed key length in UTF-8 bytes.
pub const MAX_KEY_BYTES: usize = 4096;
/// Header string for the line-based text persistence format.
pub const FORMAT_VERSION: &str = "v1";

/// Errors returned by [`MruList`] operations, key normalization, and text persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MruError {
    /// Capacity is outside [`MIN_CAPACITY`]`..=`[`MAX_CAPACITY`].
    InvalidCapacity { capacity: usize },
    /// Key string is empty.
    EmptyKey,
    /// Key length in UTF-8 bytes exceeds [`MAX_KEY_BYTES`].
    KeyTooLong { len: usize, max: usize },
    /// Key contains one or more control characters.
    ControlCharInKey,
    /// Persisted text is empty or missing its header line.
    MissingHeader,
    /// Persisted text begins with an unsupported format version header.
    UnsupportedVersion(String),
    /// A line in persisted text could not be parsed.
    MalformedLine { line: usize, detail: String },
    /// Two entries in persisted text normalize to the same key.
    DuplicateKey { line: usize, key: String },
}

impl fmt::Display for MruError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCapacity { capacity } => write!(
                f,
                "invalid MRU capacity {capacity} (must be in {MIN_CAPACITY}..={MAX_CAPACITY})"
            ),
            Self::EmptyKey => f.write_str("MRU key cannot be empty"),
            Self::KeyTooLong { len, max } => {
                write!(f, "MRU key length {len} bytes exceeds maximum {max} bytes")
            }
            Self::ControlCharInKey => f.write_str("MRU key cannot contain control characters"),
            Self::MissingHeader => f.write_str("MRU text is empty or missing version header"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported MRU format version '{v}'"),
            Self::MalformedLine { line, detail } => write!(f, "line {line}: {detail}"),
            Self::DuplicateKey { line, key } => {
                write!(f, "line {line}: duplicate MRU key '{key}'")
            }
        }
    }
}

impl std::error::Error for MruError {}

/// Single entry in an [`MruList`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MruEntry {
    /// Normalized, OS-agnostic key uniquely identifying this item.
    pub key: String,
    /// Caller-supplied display label (may contain spaces, tabs, newlines, or Unicode).
    pub label: String,
    /// Whether this item is pinned at the top and exempt from eviction.
    pub pinned: bool,
    /// Logical timestamp supplied by the caller (no system time is ever read).
    pub last_used: u64,
}

/// Bounded most-recently-used list with pinned items and deterministic text persistence.
///
/// Pinned items stay at the front in pin order and do not count toward `capacity` eviction.
/// Unpinned items follow in MRU order and are capped at `capacity`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MruList {
    /// Maximum number of unpinned entries retained before evicting the oldest unpinned item.
    pub capacity: usize,
    /// Entries stored in display order (pinned first in pin order, then unpinned in MRU order).
    pub entries: Vec<MruEntry>,
}

impl MruList {
    /// Creates an empty MRU list with `capacity` in `1..=1000`.
    pub fn new(capacity: usize) -> Result<Self, MruError> {
        validate_capacity(capacity)?;
        Ok(Self {
            capacity,
            entries: Vec::new(),
        })
    }

    /// Returns the configured unpinned eviction capacity.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns the total number of entries (pinned and unpinned).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the list contains no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the number of pinned entries.
    pub fn pinned_count(&self) -> usize {
        self.entries.iter().filter(|e| e.pinned).count()
    }

    /// Returns the number of unpinned entries.
    pub fn unpinned_count(&self) -> usize {
        self.entries.iter().filter(|e| !e.pinned).count()
    }

    /// Looks up an entry by key (after normalization). Returns `None` if invalid or absent.
    pub fn get(&self, key: &str) -> Option<&MruEntry> {
        let norm = normalize_key(key).ok()?;
        self.entries.iter().find(|e| e.key == norm)
    }

    /// Inserts a new entry or updates an existing entry with caller-supplied logical clock `now`.
    ///
    /// - If `key` already exists and is **pinned**, its `label` and `last_used` are updated in
    ///   place so pin order is preserved.
    /// - If `key` already exists and is **unpinned**, its `label` and `last_used` are updated and
    ///   it moves to the front of the unpinned section even if `now` is older than existing entries.
    /// - If `key` is new, it is inserted unpinned at the front of the unpinned section and the
    ///   oldest unpinned entry is evicted if unpinned count exceeds `capacity`.
    pub fn touch(&mut self, key: &str, label: impl Into<String>, now: u64) -> Result<(), MruError> {
        let norm = normalize_key(key)?;
        let label = label.into();

        if let Some(pos) = self.entries.iter().position(|e| e.key == norm) {
            if self.entries[pos].pinned {
                self.entries[pos].label = label;
                self.entries[pos].last_used = now;
                return Ok(());
            }
            let mut entry = self.entries.remove(pos);
            entry.label = label;
            entry.last_used = now;
            let insert_at = self.unpinned_start();
            self.entries.insert(insert_at, entry);
            self.evict_excess_unpinned();
            return Ok(());
        }

        let insert_at = self.unpinned_start();
        self.entries.insert(
            insert_at,
            MruEntry {
                key: norm,
                label,
                pinned: false,
                last_used: now,
            },
        );
        self.evict_excess_unpinned();
        Ok(())
    }

    /// Removes the entry matching `key` (after normalization), returning it if present.
    ///
    /// Returns `None` when `key` is missing or fails validation.
    pub fn remove(&mut self, key: &str) -> Option<MruEntry> {
        let norm = normalize_key(key).ok()?;
        let pos = self.entries.iter().position(|e| e.key == norm)?;
        Some(self.entries.remove(pos))
    }

    /// Pins the entry matching `key` at the end of the pinned group (preserving FIFO pin order).
    ///
    /// Pinned items do not count toward eviction, so pinning never evicts other items even when
    /// the list is full. Returns `Ok(true)` if the entry transitioned from unpinned to pinned, or
    /// `Ok(false)` if missing or already pinned.
    pub fn pin(&mut self, key: &str) -> Result<bool, MruError> {
        let norm = normalize_key(key)?;
        let Some(pos) = self.entries.iter().position(|e| e.key == norm) else {
            return Ok(false);
        };
        if self.entries[pos].pinned {
            return Ok(false);
        }

        let mut entry = self.entries.remove(pos);
        entry.pinned = true;
        let insert_at = self.unpinned_start();
        self.entries.insert(insert_at, entry);
        Ok(true)
    }

    /// Unpins the entry matching `key` and places it into the unpinned group ordered by
    /// `last_used` descending (ties broken by `key` ascending).
    ///
    /// If unpinned count exceeds `capacity`, the oldest unpinned entry is evicted. Returns
    /// `Ok(true)` if the entry transitioned from pinned to unpinned, or `Ok(false)` if missing or
    /// already unpinned.
    pub fn unpin(&mut self, key: &str) -> Result<bool, MruError> {
        let norm = normalize_key(key)?;
        let Some(pos) = self.entries.iter().position(|e| e.key == norm) else {
            return Ok(false);
        };
        if !self.entries[pos].pinned {
            return Ok(false);
        }

        let mut entry = self.entries.remove(pos);
        entry.pinned = false;

        let start = self.unpinned_start();
        let offset = self.entries[start..].iter().position(|existing| {
            entry.last_used > existing.last_used
                || (entry.last_used == existing.last_used && entry.key < existing.key)
        });
        let insert_at = match offset {
            Some(rel) => start + rel,
            None => self.entries.len(),
        };
        self.entries.insert(insert_at, entry);
        self.evict_excess_unpinned();
        Ok(true)
    }

    /// Removes all unpinned entries while preserving pinned entries in pin order.
    ///
    /// Returns the number of entries removed.
    pub fn clear_unpinned(&mut self) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| e.pinned);
        before - self.entries.len()
    }

    /// Iterates over entries in display order (pinned first in pin order, then unpinned in MRU
    /// order).
    pub fn iter(&self) -> impl Iterator<Item = &MruEntry> {
        self.entries
            .iter()
            .filter(|e| e.pinned)
            .chain(self.entries.iter().filter(|e| !e.pinned))
    }

    /// Finds entries whose normalized key starts with `prefix` (case-insensitive ASCII),
    /// returning matches in display order.
    ///
    /// Backslashes, repeated slashes, and uppercase drive prefixes in `prefix` are normalized
    /// without stripping a trailing slash so `"C:\\dir\\"` matches only descendants of `"c:/dir/"`.
    /// Returns an empty vector if `prefix` contains control characters.
    pub fn find_by_prefix(&self, prefix: &str) -> Vec<&MruEntry> {
        let Ok(norm_prefix) = normalize_prefix(prefix) else {
            return Vec::new();
        };
        self.iter()
            .filter(|e| starts_with_ascii_case_insensitive(&e.key, &norm_prefix))
            .collect()
    }

    /// Serializes the list to the `v1` line-based tab-separated text format with escaped fields.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(FORMAT_VERSION);
        out.push('\n');
        for entry in self.iter() {
            escape_field(&entry.key, &mut out);
            out.push('\t');
            escape_field(&entry.label, &mut out);
            out.push('\t');
            out.push(if entry.pinned { '1' } else { '0' });
            out.push('\t');
            out.push_str(&entry.last_used.to_string());
            out.push('\n');
        }
        out
    }

    /// Parses a `v1` persisted text representation into an [`MruList`] with `capacity`.
    ///
    /// Returns `(list, truncated_count)` where `truncated_count` is the number of trailing
    /// unpinned entries dropped because they exceeded `capacity`. Pinned entries are never
    /// truncated because they do not count toward eviction.
    ///
    /// Rejects invalid capacities, missing/unknown version headers, malformed lines, invalid
    /// escape sequences, control characters in keys (raw or escaped), and duplicate normalized
    /// keys.
    pub fn from_text(text: &str, capacity: usize) -> Result<(Self, usize), MruError> {
        validate_capacity(capacity)?;
        if text.is_empty() {
            return Err(MruError::MissingHeader);
        }

        let body = strip_single_trailing_newline(text);
        let mut lines = body.split('\n');

        let raw_header = lines.next().ok_or(MruError::MissingHeader)?;
        let header = raw_header.strip_suffix('\r').unwrap_or(raw_header);
        if header.contains('\r') {
            return Err(MruError::MalformedLine {
                line: 1,
                detail: "unexpected carriage return in header".to_string(),
            });
        }
        if header != FORMAT_VERSION {
            return Err(MruError::UnsupportedVersion(header.to_string()));
        }

        let mut pinned_entries = Vec::new();
        let mut unpinned_entries = Vec::new();
        let mut seen_keys = BTreeSet::new();

        for (idx, raw_line) in lines.enumerate() {
            let line_num = idx + 2;
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line.is_empty() {
                return Err(MruError::MalformedLine {
                    line: line_num,
                    detail: "empty line".to_string(),
                });
            }
            if line.contains('\r') {
                return Err(MruError::MalformedLine {
                    line: line_num,
                    detail: "unexpected carriage return in line".to_string(),
                });
            }

            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() != 4 {
                return Err(MruError::MalformedLine {
                    line: line_num,
                    detail: format!("expected 4 tab-separated fields, found {}", fields.len()),
                });
            }

            let raw_key = unescape_field(fields[0], line_num)?;
            let key = normalize_key(&raw_key)?;
            if !seen_keys.insert(key.clone()) {
                return Err(MruError::DuplicateKey {
                    line: line_num,
                    key,
                });
            }

            let label = unescape_field(fields[1], line_num)?;
            let pinned = match fields[2] {
                "1" => true,
                "0" => false,
                other => {
                    return Err(MruError::MalformedLine {
                        line: line_num,
                        detail: format!("invalid pinned flag '{other}' (expected '0' or '1')"),
                    });
                }
            };
            let last_used = parse_u64_strict(fields[3], line_num)?;

            let entry = MruEntry {
                key,
                label,
                pinned,
                last_used,
            };
            if pinned {
                pinned_entries.push(entry);
            } else {
                unpinned_entries.push(entry);
            }
        }

        let truncated = unpinned_entries.len().saturating_sub(capacity);
        if truncated > 0 {
            unpinned_entries.truncate(capacity);
        }

        let mut entries = Vec::with_capacity(pinned_entries.len() + unpinned_entries.len());
        entries.extend(pinned_entries);
        entries.extend(unpinned_entries);

        Ok((Self { capacity, entries }, truncated))
    }

    fn unpinned_start(&self) -> usize {
        self.entries
            .iter()
            .position(|e| !e.pinned)
            .unwrap_or(self.entries.len())
    }

    fn evict_excess_unpinned(&mut self) {
        let mut unpinned = self.unpinned_count();
        while unpinned > self.capacity {
            if let Some(pos) = self.entries.iter().rposition(|e| !e.pinned) {
                self.entries.remove(pos);
                unpinned -= 1;
            } else {
                break;
            }
        }
    }
}

/// Validates and normalizes an MRU key without touching the filesystem.
///
/// Normalization rules:
/// 1. Rejects empty strings, strings longer than [`MAX_KEY_BYTES`] UTF-8 bytes, and any string
///    containing a control character.
/// 2. Converts `'\\'` to `'/'`.
/// 3. Collapses repeated `'/'` into a single `'/'`.
/// 4. ASCII-lowercases a leading Windows drive letter prefix (`"C:/..."` -> `"c:/..."`,
///    `"C:"` -> `"c:"`).
/// 5. Strips a single trailing `'/'`, except when the normalized path is `"/"` or a drive root
///    such as `"c:/"`.
pub fn normalize_key(key: &str) -> Result<String, MruError> {
    if key.is_empty() {
        return Err(MruError::EmptyKey);
    }
    if key.len() > MAX_KEY_BYTES {
        return Err(MruError::KeyTooLong {
            len: key.len(),
            max: MAX_KEY_BYTES,
        });
    }
    if key.chars().any(char::is_control) {
        return Err(MruError::ControlCharInKey);
    }

    let normalized = normalize_slashes_and_drive(key, true);
    if normalized.is_empty() {
        return Err(MruError::EmptyKey);
    }
    Ok(normalized)
}

fn normalize_prefix(prefix: &str) -> Result<String, MruError> {
    if prefix.is_empty() {
        return Ok(String::new());
    }
    if prefix.chars().any(char::is_control) {
        return Err(MruError::ControlCharInKey);
    }
    Ok(normalize_slashes_and_drive(prefix, false))
}

fn normalize_slashes_and_drive(raw: &str, strip_trailing_slash: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_slash = false;
    for ch in raw.chars() {
        let mapped = if ch == '\\' { '/' } else { ch };
        if mapped == '/' {
            if prev_slash {
                continue;
            }
            prev_slash = true;
        } else {
            prev_slash = false;
        }
        out.push(mapped);
    }

    // ASCII-lowercase a leading drive letter prefix like "C:/..." or "C:".
    let bytes = out.as_bytes();
    let is_drive_prefix = bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/');
    if is_drive_prefix && bytes[0].is_ascii_uppercase() {
        let lower = bytes[0].to_ascii_lowercase();
        let mut rebuilt = String::with_capacity(out.len());
        rebuilt.push(lower as char);
        rebuilt.push_str(&out[1..]);
        out = rebuilt;
    }

    if strip_trailing_slash && out.ends_with('/') {
        let is_root = out == "/";
        let is_drive_root =
            out.len() == 3 && out.as_bytes()[0].is_ascii_alphabetic() && &out[1..] == ":/";
        if !is_root && !is_drive_root {
            out.pop();
        }
    }

    out
}

fn validate_capacity(capacity: usize) -> Result<(), MruError> {
    if !(MIN_CAPACITY..=MAX_CAPACITY).contains(&capacity) {
        return Err(MruError::InvalidCapacity { capacity });
    }
    Ok(())
}

fn starts_with_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    n.len() <= h.len() && h[..n.len()].eq_ignore_ascii_case(n)
}

fn strip_single_trailing_newline(text: &str) -> &str {
    if let Some(rest) = text.strip_suffix('\n') {
        rest.strip_suffix('\r').unwrap_or(rest)
    } else {
        text
    }
}

fn escape_field(field: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for ch in field.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c.is_ascii_control() => {
                let b = c as u8;
                out.push_str("\\x");
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
            c => out.push(c),
        }
    }
}

fn unescape_field(field: &str, line: usize) -> Result<String, MruError> {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(esc) = chars.next() else {
            return Err(MruError::MalformedLine {
                line,
                detail: "trailing backslash escape".to_string(),
            });
        };
        match esc {
            '\\' => out.push('\\'),
            't' => out.push('\t'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            'x' => {
                let hi = chars.next().and_then(hex_value);
                let lo = chars.next().and_then(hex_value);
                let (Some(hi), Some(lo)) = (hi, lo) else {
                    return Err(MruError::MalformedLine {
                        line,
                        detail: "invalid \\xHH escape sequence".to_string(),
                    });
                };
                let byte = (hi << 4) | lo;
                if !byte.is_ascii_control() {
                    return Err(MruError::MalformedLine {
                        line,
                        detail: format!("\\x{byte:02x} escape is only allowed for control bytes"),
                    });
                }
                out.push(byte as char);
            }
            other => {
                return Err(MruError::MalformedLine {
                    line,
                    detail: format!("unknown escape sequence '\\{other}'"),
                });
            }
        }
    }
    Ok(out)
}

fn hex_value(ch: char) -> Option<u8> {
    match ch {
        '0'..='9' => Some(ch as u8 - b'0'),
        'a'..='f' => Some(ch as u8 - b'a' + 10),
        'A'..='F' => Some(ch as u8 - b'A' + 10),
        _ => None,
    }
}

fn parse_u64_strict(s: &str, line: usize) -> Result<u64, MruError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(MruError::MalformedLine {
            line,
            detail: format!("invalid timestamp '{s}'"),
        });
    }
    s.parse::<u64>().map_err(|_| MruError::MalformedLine {
        line,
        detail: format!("timestamp overflow '{s}'"),
    })
}
