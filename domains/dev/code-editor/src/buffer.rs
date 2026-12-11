use crate::error::EditorError;
use std::io::{BufWriter, Read, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_CHILDREN: usize = 16;
const MIN_CHILDREN: usize = MAX_CHILDREN / 2;
const TARGET_LEAF_BYTES: usize = 1536;
const MAX_LEAF_BYTES: usize = 2048;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextSummary {
    pub bytes: usize,
    pub chars: usize,
    pub lines: usize,
    pub utf16: usize,
}

impl TextSummary {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        let bytes = s.len();
        if s.is_ascii() {
            let lines = count_newlines_ascii(s.as_bytes());
            return Self {
                bytes,
                chars: bytes,
                lines,
                utf16: bytes,
            };
        }
        let mut chars = 0usize;
        let mut lines = 0usize;
        let mut utf16 = 0usize;
        for ch in s.chars() {
            chars += 1;
            if ch == '\n' {
                lines += 1;
            }
            utf16 += ch.len_utf16();
        }
        Self {
            bytes,
            chars,
            lines,
            utf16,
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn add(self, other: Self) -> Self {
        Self {
            bytes: self.bytes + other.bytes,
            chars: self.chars + other.chars,
            lines: self.lines + other.lines,
            utf16: self.utf16 + other.utf16,
        }
    }
}

#[inline]
fn count_newlines_ascii(bytes: &[u8]) -> usize {
    let mut count = 0usize;
    for &b in bytes {
        if b == b'\n' {
            count += 1;
        }
    }
    count
}

#[derive(Debug, Clone)]
enum Node {
    Leaf {
        text: String,
        summary: TextSummary,
    },
    Internal {
        height: u8,
        summary: TextSummary,
        children: Vec<Node>,
    },
}

impl Node {
    fn empty() -> Self {
        Node::Leaf {
            text: String::new(),
            summary: TextSummary::default(),
        }
    }

    fn from_leaf_string(text: String) -> Self {
        let summary = TextSummary::from_str(&text);
        Node::Leaf { text, summary }
    }

    fn summary(&self) -> TextSummary {
        match self {
            Node::Leaf { summary, .. } => *summary,
            Node::Internal { summary, .. } => *summary,
        }
    }

    fn height(&self) -> u8 {
        match self {
            Node::Leaf { .. } => 0,
            Node::Internal { height, .. } => *height,
        }
    }

    fn internal(children: Vec<Node>) -> Self {
        debug_assert!(!children.is_empty());
        let height = children[0].height() + 1;
        let mut summary = TextSummary::default();
        for c in &children {
            debug_assert_eq!(c.height() + 1, height);
            summary = summary.add(c.summary());
        }
        Node::Internal {
            height,
            summary,
            children,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TextBuffer {
    root: Node,
    has_bom: bool,
    line_ending: LineEnding,
}

impl Default for TextBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl TextBuffer {
    pub fn new() -> Self {
        Self {
            root: Node::empty(),
            has_bom: false,
            line_ending: LineEnding::Lf,
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Self {
        let has_bom = text.starts_with('\u{FEFF}');
        let line_ending = detect_line_ending(text);
        if text.is_empty() {
            return Self {
                root: Node::empty(),
                has_bom,
                line_ending,
            };
        }
        let mut leaves = Vec::with_capacity(text.len() / TARGET_LEAF_BYTES + 1);
        push_str_as_leaves(text, &mut leaves);
        let root = build_tree_from_leaves(leaves);
        Self {
            root,
            has_bom,
            line_ending,
        }
    }

    pub fn open_file(path: &Path, file_limit_bytes: usize) -> Result<Self, EditorError> {
        let mut file = std::fs::File::open(path)?;
        let meta = file.metadata()?;
        if meta.len() > file_limit_bytes as u64 {
            let bytes = usize::try_from(meta.len()).unwrap_or(usize::MAX);
            return Err(EditorError::InsertTooLarge {
                bytes,
                max: file_limit_bytes,
            });
        }

        let estimated_leaves = (meta.len() as usize / TARGET_LEAF_BYTES).saturating_add(2);
        let mut leaves = Vec::with_capacity(estimated_leaves);
        let mut read_buf = vec![0u8; 256 * 1024];
        let mut carry = [0u8; 4];
        let mut carry_len = 0usize;
        let mut total_read = 0u64;
        let mut first_bytes = [0u8; 3];
        let mut first_len = 0usize;
        let mut saw_lf = false;
        let mut saw_crlf = false;
        let mut prev_was_cr = false;

        loop {
            let n = file.read(&mut read_buf)?;
            if n == 0 {
                break;
            }
            total_read += n as u64;
            if total_read > file_limit_bytes as u64 {
                return Err(EditorError::InsertTooLarge {
                    bytes: usize::try_from(total_read).unwrap_or(usize::MAX),
                    max: file_limit_bytes,
                });
            }

            let chunk = &read_buf[..n];
            if first_len < 3 {
                let take = (3 - first_len).min(chunk.len());
                first_bytes[first_len..first_len + take].copy_from_slice(&chunk[..take]);
                first_len += take;
            }

            // Combine carry bytes if needed
            let mut start_idx = 0usize;
            if carry_len > 0 {
                while carry_len < 4 && start_idx < chunk.len() {
                    carry[carry_len] = chunk[start_idx];
                    carry_len += 1;
                    start_idx += 1;
                    if let Ok(s) = std::str::from_utf8(&carry[..carry_len]) {
                        scan_line_endings_bytes(s.as_bytes(), &mut saw_lf, &mut saw_crlf, &mut prev_was_cr);
                        append_chunk_to_leaves(s, &mut leaves);
                        carry_len = 0;
                        break;
                    }
                }
                if carry_len > 0 {
                    // Either need more bytes from next read (if chunk exhausted) or invalid UTF-8
                    if start_idx == chunk.len() && carry_len < 4 {
                        if let Err(e) = std::str::from_utf8(&carry[..carry_len]) {
                            if e.error_len().is_none() {
                                continue;
                            }
                        }
                    }
                    return Err(EditorError::InvalidEncoding(
                        "invalid UTF-8 sequence in file".to_string(),
                    ));
                }
            }

            let rem = &chunk[start_idx..];
            if rem.is_empty() {
                continue;
            }
            match std::str::from_utf8(rem) {
                Ok(s) => {
                    scan_line_endings_bytes(s.as_bytes(), &mut saw_lf, &mut saw_crlf, &mut prev_was_cr);
                    append_chunk_to_leaves(s, &mut leaves);
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if err.error_len().is_some() {
                        return Err(EditorError::InvalidEncoding(format!(
                            "invalid UTF-8 at byte offset {}",
                            total_read as usize - n + start_idx + valid_up_to
                        )));
                    }
                    // Incomplete multi-byte sequence at end of read_buf
                    if valid_up_to > 0 {
                        // SAFETY: valid_up_to is guaranteed valid UTF-8 by std::str::from_utf8
                        let valid = unsafe { std::str::from_utf8_unchecked(&rem[..valid_up_to]) };
                        scan_line_endings_bytes(
                            valid.as_bytes(),
                            &mut saw_lf,
                            &mut saw_crlf,
                            &mut prev_was_cr,
                        );
                        append_chunk_to_leaves(valid, &mut leaves);
                    }
                    let tail = &rem[valid_up_to..];
                    carry[..tail.len()].copy_from_slice(tail);
                    carry_len = tail.len();
                }
            }
        }

        if carry_len > 0 {
            return Err(EditorError::InvalidEncoding(
                "truncated UTF-8 sequence at EOF".to_string(),
            ));
        }

        let has_bom = first_len == 3 && first_bytes == [0xEF, 0xBB, 0xBF];
        let line_ending = match (saw_lf, saw_crlf) {
            (false, false) => LineEnding::Lf,
            (true, false) => LineEnding::Lf,
            (false, true) => LineEnding::Crlf,
            (true, true) => LineEnding::Mixed,
        };

        let root = if leaves.is_empty() {
            Node::empty()
        } else {
            build_tree_from_leaves(leaves)
        };

        Ok(Self {
            root,
            has_bom,
            line_ending,
        })
    }

    pub fn save_to_file(&self, path: &Path) -> Result<(), EditorError> {
        let parent = path.parent().ok_or_else(|| {
            EditorError::IoError(format!("path '{}' has no parent directory", path.display()))
        })?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| EditorError::IoError("invalid target file name".to_string()))?;
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
        let temp_path = parent.join(temp_name);

        let write_result = (|| -> Result<(), EditorError> {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            let mut writer = BufWriter::with_capacity(65_536, file);
            self.save_to_writer(&mut writer)?;
            writer.flush()?;
            let inner = writer
                .into_inner()
                .map_err(|e| EditorError::IoError(e.error().to_string()))?;
            inner.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err);
        }

        if let Err(err) = std::fs::rename(&temp_path, path) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(EditorError::IoError(err.to_string()));
        }

        Ok(())
    }

    pub fn save_to_writer<W: Write>(&self, writer: &mut W) -> Result<(), EditorError> {
        write_node(&self.root, writer)?;
        writer.flush()?;
        Ok(())
    }

    #[inline]
    pub fn summary(&self) -> TextSummary {
        self.root.summary()
    }

    #[inline]
    pub fn len_bytes(&self) -> usize {
        self.root.summary().bytes
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len_bytes() == 0
    }

    #[inline]
    pub fn len_chars(&self) -> usize {
        self.root.summary().chars
    }

    #[inline]
    pub fn len_lines(&self) -> usize {
        self.root.summary().lines + 1
    }

    #[inline]
    pub fn len_utf16(&self) -> usize {
        self.root.summary().utf16
    }

    #[inline]
    pub fn has_bom(&self) -> bool {
        self.has_bom
    }

    #[inline]
    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn is_char_boundary(&self, byte: usize) -> bool {
        if byte > self.len_bytes() {
            return false;
        }
        if byte == 0 || byte == self.len_bytes() {
            return true;
        }
        let mut cur = &self.root;
        let mut rem = byte;
        loop {
            match cur {
                Node::Leaf { text, .. } => return text.is_char_boundary(rem),
                Node::Internal { children, .. } => {
                    let mut found = false;
                    for child in children {
                        let cbytes = child.summary().bytes;
                        if rem < cbytes {
                            cur = child;
                            found = true;
                            break;
                        }
                        if rem == cbytes {
                            return true;
                        }
                        rem -= cbytes;
                    }
                    if !found {
                        return false;
                    }
                }
            }
        }
    }

    pub fn validate_char_boundary(&self, byte: usize) -> Result<(), EditorError> {
        let len = self.len_bytes();
        if byte > len {
            return Err(EditorError::OutOfBounds { offset: byte, len });
        }
        if !self.is_char_boundary(byte) {
            return Err(EditorError::InvalidUtf8Boundary(byte));
        }
        Ok(())
    }

    pub fn validate_range(&self, range: &Range<usize>) -> Result<(), EditorError> {
        if range.start > range.end {
            return Err(EditorError::InvalidRange {
                start: range.start,
                end: range.end,
            });
        }
        self.validate_char_boundary(range.start)?;
        self.validate_char_boundary(range.end)?;
        Ok(())
    }

    pub fn slice_bytes(&self, range: Range<usize>) -> Result<String, EditorError> {
        self.validate_range(&range)?;
        if range.start == range.end {
            return Ok(String::new());
        }
        let mut out = String::with_capacity(range.end - range.start);
        collect_range(&self.root, 0, range.start, range.end, &mut out);
        Ok(out)
    }

    /// Returns a contiguous leaf byte slice starting at `byte` (empty at EOF).
    /// Useful for zero-copy incremental parsing callbacks (e.g. `tree-sitter`).
    pub fn leaf_bytes_at(&self, byte: usize) -> &[u8] {
        if byte >= self.len_bytes() {
            return &[];
        }
        let mut cur = &self.root;
        let mut rem = byte;
        loop {
            match cur {
                Node::Leaf { text, .. } => return &text.as_bytes()[rem..],
                Node::Internal { children, .. } => {
                    let mut advanced = false;
                    for child in children {
                        let cbytes = child.summary().bytes;
                        if rem < cbytes {
                            cur = child;
                            advanced = true;
                            break;
                        }
                        rem -= cbytes;
                    }
                    if !advanced {
                        return &[];
                    }
                }
            }
        }
    }

    /// Returns `(line, byte_column)` for a valid UTF-8 byte offset.
    pub fn byte_to_point(&self, byte: usize) -> Result<(usize, usize), EditorError> {
        self.validate_char_boundary(byte)?;
        let line = self.line_at_byte(byte)?;
        let line_start = self.line_start_byte(line)?;
        Ok((line, byte - line_start))
    }

    /// Floors `end` down to a valid UTF-8 char boundary >= `start` (returns truncated flag).
    pub fn slice_bytes_capped(
        &self,
        start: usize,
        max_end: usize,
    ) -> Result<(String, usize), EditorError> {
        self.validate_char_boundary(start)?;
        let capped_end = max_end.min(self.len_bytes());
        if capped_end <= start {
            return Ok((String::new(), start));
        }
        let mut actual_end = capped_end;
        while actual_end > start && !self.is_char_boundary(actual_end) {
            actual_end -= 1;
        }
        let mut out = String::with_capacity(actual_end - start);
        collect_range(&self.root, 0, start, actual_end, &mut out);
        Ok((out, actual_end))
    }

    pub fn to_text(&self) -> String {
        let mut out = String::with_capacity(self.len_bytes());
        collect_all(&self.root, &mut out);
        out
    }

    pub fn byte_to_utf16(&self, byte: usize) -> Result<usize, EditorError> {
        let len = self.len_bytes();
        if byte > len {
            return Err(EditorError::OutOfBounds { offset: byte, len });
        }
        if byte == 0 {
            return Ok(0);
        }
        if byte == len {
            return Ok(self.len_utf16());
        }

        let mut cur = &self.root;
        let mut rem = byte;
        let mut utf16_acc = 0usize;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    if !text.is_char_boundary(rem) {
                        return Err(EditorError::InvalidUtf8Boundary(byte));
                    }
                    if text.is_ascii() {
                        return Ok(utf16_acc + rem);
                    }
                    let prefix_u16: usize = text[..rem].chars().map(char::len_utf16).sum();
                    return Ok(utf16_acc + prefix_u16);
                }
                Node::Internal { children, .. } => {
                    for child in children {
                        let s = child.summary();
                        if rem < s.bytes {
                            cur = child;
                            break;
                        }
                        utf16_acc += s.utf16;
                        rem -= s.bytes;
                        if rem == 0 {
                            return Ok(utf16_acc);
                        }
                    }
                }
            }
        }
    }

    pub fn utf16_to_byte(&self, utf16: usize) -> Result<usize, EditorError> {
        let total_u16 = self.len_utf16();
        if utf16 > total_u16 {
            return Err(EditorError::OutOfBounds {
                offset: utf16,
                len: total_u16,
            });
        }
        if utf16 == 0 {
            return Ok(0);
        }
        if utf16 == total_u16 {
            return Ok(self.len_bytes());
        }

        let mut cur = &self.root;
        let mut rem = utf16;
        let mut byte_acc = 0usize;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    if text.is_ascii() {
                        return Ok(byte_acc + rem);
                    }
                    let mut u16_pos = 0usize;
                    for (idx, ch) in text.char_indices() {
                        if u16_pos == rem {
                            return Ok(byte_acc + idx);
                        }
                        let w = ch.len_utf16();
                        if u16_pos + w > rem {
                            return Err(EditorError::InvalidEncoding(format!(
                                "UTF-16 offset {utf16} splits a surrogate pair"
                            )));
                        }
                        u16_pos += w;
                    }
                    return Ok(byte_acc + text.len());
                }
                Node::Internal { children, .. } => {
                    for child in children {
                        let s = child.summary();
                        if rem < s.utf16 {
                            cur = child;
                            break;
                        }
                        byte_acc += s.bytes;
                        rem -= s.utf16;
                        if rem == 0 {
                            return Ok(byte_acc);
                        }
                    }
                }
            }
        }
    }

    pub fn byte_to_char(&self, byte: usize) -> Result<usize, EditorError> {
        let len = self.len_bytes();
        if byte > len {
            return Err(EditorError::OutOfBounds { offset: byte, len });
        }
        if byte == 0 {
            return Ok(0);
        }
        if byte == len {
            return Ok(self.len_chars());
        }
        let mut cur = &self.root;
        let mut rem = byte;
        let mut char_acc = 0usize;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    if !text.is_char_boundary(rem) {
                        return Err(EditorError::InvalidUtf8Boundary(byte));
                    }
                    if text.is_ascii() {
                        return Ok(char_acc + rem);
                    }
                    return Ok(char_acc + text[..rem].chars().count());
                }
                Node::Internal { children, .. } => {
                    for child in children {
                        let s = child.summary();
                        if rem < s.bytes {
                            cur = child;
                            break;
                        }
                        char_acc += s.chars;
                        rem -= s.bytes;
                        if rem == 0 {
                            return Ok(char_acc);
                        }
                    }
                }
            }
        }
    }

    pub fn line_start_byte(&self, line: usize) -> Result<usize, EditorError> {
        let total_lines = self.len_lines();
        if line >= total_lines {
            return Err(EditorError::OutOfBounds {
                offset: line,
                len: total_lines,
            });
        }
        if line == 0 {
            return Ok(0);
        }

        // Find the byte offset immediately after the `line`-th '\n' (1-indexed: target_nl = line).
        let mut cur = &self.root;
        let mut rem_nl = line; // >= 1
        let mut byte_acc = 0usize;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    let bytes = text.as_bytes();
                    for (idx, &b) in bytes.iter().enumerate() {
                        if b == b'\n' {
                            rem_nl -= 1;
                            if rem_nl == 0 {
                                return Ok(byte_acc + idx + 1);
                            }
                        }
                    }
                    unreachable!("leaf summary guaranteed newline exists");
                }
                Node::Internal { children, .. } => {
                    for child in children {
                        let s = child.summary();
                        if rem_nl <= s.lines {
                            cur = child;
                            break;
                        }
                        rem_nl -= s.lines;
                        byte_acc += s.bytes;
                    }
                }
            }
        }
    }

    pub fn line_end_byte(&self, line: usize) -> Result<usize, EditorError> {
        let total_lines = self.len_lines();
        if line >= total_lines {
            return Err(EditorError::OutOfBounds {
                offset: line,
                len: total_lines,
            });
        }
        if line + 1 == total_lines {
            return Ok(self.len_bytes());
        }
        // End of `line` (excluding '\n') is 1 byte before start of `line + 1`.
        let next_start = self.line_start_byte(line + 1)?;
        Ok(next_start - 1)
    }

    pub fn line_byte_range(&self, line: usize) -> Result<Range<usize>, EditorError> {
        let start = self.line_start_byte(line)?;
        let end = self.line_end_byte(line)?;
        Ok(start..end)
    }

    /// Returns `(line, char_col, utf16_col)` for a valid UTF-8 byte offset.
    pub fn byte_to_line_col(&self, byte: usize) -> Result<(usize, usize, usize), EditorError> {
        self.validate_char_boundary(byte)?;
        let line = self.line_at_byte(byte)?;
        let line_start = self.line_start_byte(line)?;
        let line_start_chars = self.byte_to_char(line_start)?;
        let byte_chars = self.byte_to_char(byte)?;
        let line_start_u16 = self.byte_to_utf16(line_start)?;
        let byte_u16 = self.byte_to_utf16(byte)?;
        Ok((line, byte_chars - line_start_chars, byte_u16 - line_start_u16))
    }

    pub fn line_at_byte(&self, byte: usize) -> Result<usize, EditorError> {
        self.validate_char_boundary(byte)?;
        if byte == 0 {
            return Ok(0);
        }
        if byte == self.len_bytes() {
            return Ok(self.root.summary().lines);
        }
        let mut cur = &self.root;
        let mut rem = byte;
        let mut lines_acc = 0usize;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    let nl = count_newlines_ascii(&text.as_bytes()[..rem]);
                    return Ok(lines_acc + nl);
                }
                Node::Internal { children, .. } => {
                    for child in children {
                        let s = child.summary();
                        if rem < s.bytes {
                            cur = child;
                            break;
                        }
                        lines_acc += s.lines;
                        rem -= s.bytes;
                        if rem == 0 {
                            return Ok(lines_acc);
                        }
                    }
                }
            }
        }
    }

    pub fn line_col_to_byte(&self, line: usize, char_col: usize) -> Result<usize, EditorError> {
        let range = self.line_byte_range(line)?;
        let start_chars = self.byte_to_char(range.start)?;
        let end_chars = self.byte_to_char(range.end)?;
        let line_chars = end_chars - start_chars;
        if char_col > line_chars {
            return Err(EditorError::OutOfBounds {
                offset: char_col,
                len: line_chars,
            });
        }
        if char_col == 0 {
            return Ok(range.start);
        }
        if char_col == line_chars {
            return Ok(range.end);
        }
        self.char_to_byte(start_chars + char_col)
    }

    pub fn line_utf16_col_to_byte(&self, line: usize, utf16_col: usize) -> Result<usize, EditorError> {
        let range = self.line_byte_range(line)?;
        let start_u16 = self.byte_to_utf16(range.start)?;
        let end_u16 = self.byte_to_utf16(range.end)?;
        let line_u16 = end_u16 - start_u16;
        if utf16_col > line_u16 {
            return Err(EditorError::OutOfBounds {
                offset: utf16_col,
                len: line_u16,
            });
        }
        if utf16_col == 0 {
            return Ok(range.start);
        }
        if utf16_col == line_u16 {
            return Ok(range.end);
        }
        self.utf16_to_byte(start_u16 + utf16_col)
    }

    pub fn char_to_byte(&self, char_idx: usize) -> Result<usize, EditorError> {
        let total = self.len_chars();
        if char_idx > total {
            return Err(EditorError::OutOfBounds {
                offset: char_idx,
                len: total,
            });
        }
        if char_idx == 0 {
            return Ok(0);
        }
        if char_idx == total {
            return Ok(self.len_bytes());
        }
        let mut cur = &self.root;
        let mut rem = char_idx;
        let mut byte_acc = 0usize;
        loop {
            match cur {
                Node::Leaf { text, .. } => {
                    if text.is_ascii() {
                        return Ok(byte_acc + rem);
                    }
                    for (idx, _) in text.char_indices() {
                        if rem == 0 {
                            return Ok(byte_acc + idx);
                        }
                        rem -= 1;
                    }
                    return Ok(byte_acc + text.len());
                }
                Node::Internal { children, .. } => {
                    for child in children {
                        let s = child.summary();
                        if rem < s.chars {
                            cur = child;
                            break;
                        }
                        byte_acc += s.bytes;
                        rem -= s.chars;
                        if rem == 0 {
                            return Ok(byte_acc);
                        }
                    }
                }
            }
        }
    }

    pub fn viewport_slice(
        &self,
        start_line: usize,
        line_count: usize,
        max_bytes_per_line: usize,
    ) -> Result<Vec<(usize, usize, String, bool)>, EditorError> {
        let total = self.len_lines();
        if start_line >= total || line_count == 0 {
            return Ok(Vec::new());
        }
        let end_line = start_line.saturating_add(line_count).min(total);
        let mut out = Vec::with_capacity(end_line - start_line);
        for line in start_line..end_line {
            let line_start = self.line_start_byte(line)?;
            let line_end = self.line_end_byte(line)?;
            let max_end = line_start.saturating_add(max_bytes_per_line).min(line_end);
            let (text, actual_end) = self.slice_bytes_capped(line_start, max_end)?;
            let truncated = actual_end < line_end;
            out.push((line, line_start, text, truncated));
        }
        Ok(out)
    }

    pub fn replace(&mut self, range: Range<usize>, text: &str) -> Result<(), EditorError> {
        self.validate_range(&range)?;
        if range.start == range.end && text.is_empty() {
            return Ok(());
        }

        // Fast path: edit fits inside a single leaf without exceeding MAX_LEAF_BYTES
        if try_replace_in_single_leaf(&mut self.root, range.start, range.end, text) {
            self.refresh_metadata_after_edit(range.start, text);
            return Ok(());
        }

        let root = std::mem::replace(&mut self.root, Node::empty());
        let (left, mid_right) = split_node(root, range.start);
        let (_deleted, right) = split_node(mid_right, range.end - range.start);

        let mid = if text.is_empty() {
            Node::empty()
        } else {
            let mut leaves = Vec::with_capacity(text.len() / TARGET_LEAF_BYTES + 1);
            push_str_as_leaves(text, &mut leaves);
            build_tree_from_leaves(leaves)
        };

        let merged = concat_nodes(left, mid);
        self.root = concat_nodes(merged, right);
        self.refresh_metadata_after_edit(range.start, text);
        Ok(())
    }

    fn refresh_metadata_after_edit(&mut self, edit_start: usize, inserted: &str) {
        if edit_start < 3 {
            let prefix_len = self.len_bytes().min(3);
            if let Ok(prefix) = self.slice_bytes_capped(0, prefix_len) {
                self.has_bom = prefix.0.as_bytes() == [0xEF, 0xBB, 0xBF];
            }
        }
        if !inserted.is_empty() {
            let mut saw_lf = false;
            let mut saw_crlf = false;
            let mut prev_cr = false;
            scan_line_endings_bytes(inserted.as_bytes(), &mut saw_lf, &mut saw_crlf, &mut prev_cr);
            match (self.line_ending, saw_lf, saw_crlf) {
                (LineEnding::Lf, _, true) | (LineEnding::Crlf, true, _) => {
                    self.line_ending = LineEnding::Mixed;
                }
                _ => {}
            }
        }
    }
}

fn try_replace_in_single_leaf(
    node: &mut Node,
    start: usize,
    end: usize,
    insert: &str,
) -> bool {
    match node {
        Node::Leaf { text, summary } => {
            let new_len = text.len() - (end - start) + insert.len();
            if new_len <= MAX_LEAF_BYTES {
                text.replace_range(start..end, insert);
                *summary = TextSummary::from_str(text);
                true
            } else {
                false
            }
        }
        Node::Internal {
            summary, children, ..
        } => {
            let mut offset = 0usize;
            for child in children.iter_mut() {
                let cbytes = child.summary().bytes;
                let child_end = offset + cbytes;
                if start >= offset && end <= child_end {
                    let local_start = start - offset;
                    let local_end = end - offset;
                    // Avoid shrinking non-root leaf to empty
                    if matches!(child, Node::Leaf { .. })
                        && (cbytes - (end - start) + insert.len()) == 0
                    {
                        return false;
                    }
                    if try_replace_in_single_leaf(child, local_start, local_end, insert) {
                        let mut acc = TextSummary::default();
                        for c in children.iter() {
                            acc = acc.add(c.summary());
                        }
                        *summary = acc;
                        return true;
                    }
                    return false;
                }
                offset = child_end;
            }
            false
        }
    }
}

fn split_node(node: Node, offset: usize) -> (Node, Node) {
    let total = node.summary().bytes;
    if offset == 0 {
        return (Node::empty(), node);
    }
    if offset >= total {
        return (node, Node::empty());
    }
    match node {
        Node::Leaf { mut text, .. } => {
            let right_str = text.split_off(offset);
            (
                Node::from_leaf_string(text),
                Node::from_leaf_string(right_str),
            )
        }
        Node::Internal { children, .. } => {
            let mut left_children = Vec::new();
            let mut right_children = Vec::new();
            let mut rem = offset;
            let mut split_done = false;
            for child in children {
                if split_done {
                    right_children.push(child);
                    continue;
                }
                let cbytes = child.summary().bytes;
                if rem >= cbytes {
                    rem -= cbytes;
                    left_children.push(child);
                    if rem == 0 {
                        split_done = true;
                    }
                } else {
                    let (l, r) = split_node(child, rem);
                    if l.summary().bytes > 0 {
                        left_children.push(l);
                    }
                    if r.summary().bytes > 0 {
                        right_children.push(r);
                    }
                    split_done = true;
                }
            }
            let left_node = build_from_child_forest(left_children);
            let right_node = build_from_child_forest(right_children);
            (left_node, right_node)
        }
    }
}

fn build_from_child_forest(nodes: Vec<Node>) -> Node {
    let non_empty: Vec<Node> = nodes
        .into_iter()
        .filter(|n| n.summary().bytes > 0)
        .collect();
    if non_empty.is_empty() {
        return Node::empty();
    }
    let mut it = non_empty.into_iter();
    let mut acc = it.next().unwrap();
    for n in it {
        acc = concat_nodes(acc, n);
    }
    acc
}

fn concat_nodes(left: Node, right: Node) -> Node {
    if left.summary().bytes == 0 {
        return right;
    }
    if right.summary().bytes == 0 {
        return left;
    }
    if left.height() == right.height() {
        if let (Node::Leaf { text: lt, .. }, Node::Leaf { text: rt, .. }) = (&left, &right) {
            if lt.len() + rt.len() <= MAX_LEAF_BYTES {
                let mut combined = String::with_capacity(lt.len() + rt.len());
                combined.push_str(lt);
                combined.push_str(rt);
                return Node::from_leaf_string(combined);
            }
            return Node::internal(vec![left, right]);
        }
        return Node::internal(vec![left, right]);
    }
    if left.height() > right.height() {
        let new_nodes = concat_into_left(left, right);
        if new_nodes.len() == 1 {
            new_nodes.into_iter().next().unwrap()
        } else {
            Node::internal(new_nodes)
        }
    } else {
        let new_nodes = concat_into_right(left, right);
        if new_nodes.len() == 1 {
            new_nodes.into_iter().next().unwrap()
        } else {
            Node::internal(new_nodes)
        }
    }
}

fn concat_into_left(left: Node, right: Node) -> Vec<Node> {
    match left {
        Node::Leaf { .. } => unreachable!(),
        Node::Internal {
            height,
            mut children,
            ..
        } => {
            if height - 1 == right.height() {
                if let (Some(Node::Leaf { text: last, .. }), Node::Leaf { text: rt, .. }) =
                    (children.last_mut(), &right)
                {
                    if last.len() + rt.len() <= MAX_LEAF_BYTES {
                        last.push_str(rt);
                        let updated = Node::from_leaf_string(std::mem::take(last));
                        *children.last_mut().unwrap() = updated;
                        return vec![Node::internal(children)];
                    }
                }
                children.push(right);
                split_children_if_full(children)
            } else {
                let last = children.pop().unwrap();
                let merged = concat_into_left(last, right);
                children.extend(merged);
                split_children_if_full(children)
            }
        }
    }
}

fn concat_into_right(left: Node, right: Node) -> Vec<Node> {
    match right {
        Node::Leaf { .. } => unreachable!(),
        Node::Internal {
            height,
            mut children,
            ..
        } => {
            if height - 1 == left.height() {
                if let (Node::Leaf { text: lt, .. }, Some(Node::Leaf { text: first, .. })) =
                    (&left, children.first_mut())
                {
                    if lt.len() + first.len() <= MAX_LEAF_BYTES {
                        let mut combined = String::with_capacity(lt.len() + first.len());
                        combined.push_str(lt);
                        combined.push_str(first);
                        children[0] = Node::from_leaf_string(combined);
                        return vec![Node::internal(children)];
                    }
                }
                children.insert(0, left);
                split_children_if_full(children)
            } else {
                let first = children.remove(0);
                let merged = concat_into_right(left, first);
                let mut combined = Vec::with_capacity(merged.len() + children.len());
                combined.extend(merged);
                combined.extend(children);
                split_children_if_full(combined)
            }
        }
    }
}

fn split_children_if_full(children: Vec<Node>) -> Vec<Node> {
    if children.len() <= MAX_CHILDREN {
        return vec![Node::internal(children)];
    }
    let mut out = Vec::new();
    let mut rest = children;
    while rest.len() > MAX_CHILDREN {
        let take = MIN_CHILDREN.min(rest.len() - MIN_CHILDREN);
        let tail = rest.split_off(take);
        out.push(Node::internal(rest));
        rest = tail;
    }
    out.push(Node::internal(rest));
    out
}

fn append_chunk_to_leaves(s: &str, leaves: &mut Vec<Node>) {
    let mut rem = s;
    if let Some(Node::Leaf { text, summary }) = leaves.last_mut() {
        if text.len() < TARGET_LEAF_BYTES {
            let need = (MAX_LEAF_BYTES - text.len()).min(rem.len());
            let mut split = need;
            while split > 0 && !rem.is_char_boundary(split) {
                split -= 1;
            }
            if split > 0 {
                text.push_str(&rem[..split]);
                *summary = TextSummary::from_str(text);
                rem = &rem[split..];
            }
        }
    }
    if !rem.is_empty() {
        push_str_as_leaves(rem, leaves);
    }
}

fn push_str_as_leaves(mut s: &str, leaves: &mut Vec<Node>) {
    while !s.is_empty() {
        if s.len() <= MAX_LEAF_BYTES {
            leaves.push(Node::from_leaf_string(s.to_string()));
            break;
        }
        let mut split = TARGET_LEAF_BYTES;
        while split > 0 && !s.is_char_boundary(split) {
            split -= 1;
        }
        if split == 0 {
            split = s.chars().next().map(char::len_utf8).unwrap_or(s.len());
        }
        let (head, tail) = s.split_at(split);
        leaves.push(Node::from_leaf_string(head.to_string()));
        s = tail;
    }
}

fn build_tree_from_leaves(mut nodes: Vec<Node>) -> Node {
    if nodes.is_empty() {
        return Node::empty();
    }
    while nodes.len() > 1 {
        let mut parents = Vec::with_capacity(nodes.len().div_ceil(MAX_CHILDREN));
        let mut iter = nodes.into_iter();
        loop {
            let mut group = Vec::with_capacity(MAX_CHILDREN);
            for _ in 0..MAX_CHILDREN {
                if let Some(n) = iter.next() {
                    group.push(n);
                } else {
                    break;
                }
            }
            if group.is_empty() {
                break;
            }
            parents.push(Node::internal(group));
        }
        // Rebalance last group if it has 1 child and previous group can donate
        if parents.len() >= 2 {
            let last_len = match parents.last() {
                Some(Node::Internal { children, .. }) => children.len(),
                _ => 0,
            };
            if last_len < MIN_CHILDREN {
                let mut last = match parents.pop().unwrap() {
                    Node::Internal { children, .. } => children,
                    _ => unreachable!(),
                };
                let mut prev = match parents.pop().unwrap() {
                    Node::Internal { children, .. } => children,
                    _ => unreachable!(),
                };
                let total = prev.len() + last.len();
                let prev_keep = total / 2;
                while prev.len() > prev_keep {
                    last.insert(0, prev.pop().unwrap());
                }
                parents.push(Node::internal(prev));
                parents.push(Node::internal(last));
            }
        }
        nodes = parents;
    }
    nodes.into_iter().next().unwrap()
}

fn collect_range(
    node: &Node,
    node_start: usize,
    query_start: usize,
    query_end: usize,
    out: &mut String,
) {
    let node_end = node_start + node.summary().bytes;
    if query_end <= node_start || query_start >= node_end {
        return;
    }
    match node {
        Node::Leaf { text, .. } => {
            let local_start = query_start.saturating_sub(node_start);
            let local_end = (query_end - node_start).min(text.len());
            out.push_str(&text[local_start..local_end]);
        }
        Node::Internal { children, .. } => {
            let mut offset = node_start;
            for child in children {
                let cbytes = child.summary().bytes;
                if query_end <= offset {
                    break;
                }
                if query_start < offset + cbytes {
                    collect_range(child, offset, query_start, query_end, out);
                }
                offset += cbytes;
            }
        }
    }
}

fn collect_all(node: &Node, out: &mut String) {
    match node {
        Node::Leaf { text, .. } => out.push_str(text),
        Node::Internal { children, .. } => {
            for child in children {
                collect_all(child, out);
            }
        }
    }
}

fn write_node<W: Write>(node: &Node, writer: &mut W) -> Result<(), EditorError> {
    match node {
        Node::Leaf { text, .. } => {
            writer.write_all(text.as_bytes())?;
            Ok(())
        }
        Node::Internal { children, .. } => {
            for child in children {
                write_node(child, writer)?;
            }
            Ok(())
        }
    }
}

fn detect_line_ending(text: &str) -> LineEnding {
    let mut saw_lf = false;
    let mut saw_crlf = false;
    let mut prev_cr = false;
    scan_line_endings_bytes(text.as_bytes(), &mut saw_lf, &mut saw_crlf, &mut prev_cr);
    match (saw_lf, saw_crlf) {
        (false, false) => LineEnding::Lf,
        (true, false) => LineEnding::Lf,
        (false, true) => LineEnding::Crlf,
        (true, true) => LineEnding::Mixed,
    }
}

fn scan_line_endings_bytes(
    bytes: &[u8],
    saw_lf: &mut bool,
    saw_crlf: &mut bool,
    prev_was_cr: &mut bool,
) {
    for &b in bytes {
        if b == b'\n' {
            if *prev_was_cr {
                *saw_crlf = true;
            } else {
                *saw_lf = true;
            }
        }
        *prev_was_cr = b == b'\r';
    }
}
