use crate::buffer::TextBuffer;
use crate::error::EditorError;

const TARGET_CHUNK_BYTES: usize = 4096;
const SOFT_FALLBACK_BYTES: usize = 6144;
const MAX_CHUNK_BYTES: usize = 8192;
const BOUNDARY_GUARD_BYTES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureKind {
    Keyword,
    Type,
    Function,
    String,
    Comment,
    Number,
    Operator,
    Punctuation,
    Identifier,
    Attribute,
    Lifetime,
    Macro,
    Boolean,
}

impl CaptureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keyword => "Keyword",
            Self::Type => "Type",
            Self::Function => "Function",
            Self::String => "String",
            Self::Comment => "Comment",
            Self::Number => "Number",
            Self::Operator => "Operator",
            Self::Punctuation => "Punctuation",
            Self::Identifier => "Identifier",
            Self::Attribute => "Attribute",
            Self::Lifetime => "Lifetime",
            Self::Macro => "Macro",
            Self::Boolean => "Boolean",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "Keyword" => Some(Self::Keyword),
            "Type" => Some(Self::Type),
            "Function" => Some(Self::Function),
            "String" => Some(Self::String),
            "Comment" => Some(Self::Comment),
            "Number" => Some(Self::Number),
            "Operator" => Some(Self::Operator),
            "Punctuation" => Some(Self::Punctuation),
            "Identifier" => Some(Self::Identifier),
            "Attribute" => Some(Self::Attribute),
            "Lifetime" => Some(Self::Lifetime),
            "Macro" => Some(Self::Macro),
            "Boolean" => Some(Self::Boolean),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighlightSpan {
    pub start: usize,
    pub end: usize,
    pub kind: CaptureKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LexState {
    Normal,
    NormalAfterFn,
    LineComment,
    BlockComment { depth: u32 },
    String { escaped: bool },
    ByteString { escaped: bool },
    CString { escaped: bool },
    RawString { hashes: u16 },
    RawByteString { hashes: u16 },
    RawCString { hashes: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighlightChunk {
    pub byte_len: u32,
    pub entry_state: LexState,
    pub exit_state: LexState,
}

#[derive(Debug, Clone, Default)]
pub struct Highlighter {
    chunks: Vec<HighlightChunk>,
    total_bytes: usize,
}

impl Highlighter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    pub fn chunks(&self) -> &[HighlightChunk] {
        &self.chunks
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn rebuild_full(&mut self, buf: &TextBuffer) -> Result<(), EditorError> {
        self.chunks.clear();
        let len = buf.len_bytes();
        self.total_bytes = len;
        if len == 0 {
            return Ok(());
        }

        let mut offset = 0usize;
        let mut state = LexState::Normal;
        while offset < len {
            let max_end = offset.saturating_add(MAX_CHUNK_BYTES).min(len);
            let (slice, actual_end) = buf.slice_bytes_capped(offset, max_end)?;
            if slice.is_empty() {
                return Err(EditorError::HighlightError(
                    "empty chunk encountered during rebuild".to_string(),
                ));
            }
            let (consumed, exit_state) = lex_chunk_choose_split_with(
                &slice,
                state,
                actual_end == len,
                TARGET_CHUNK_BYTES,
                SOFT_FALLBACK_BYTES,
            );
            let chunk_len = consumed.max(1);
            self.chunks.push(HighlightChunk {
                byte_len: chunk_len as u32,
                entry_state: state,
                exit_state,
            });
            state = exit_state;
            offset += chunk_len;
        }
        Ok(())
    }

    pub fn apply_edit(
        &mut self,
        buf: &TextBuffer,
        edit_start: usize,
        old_len: usize,
        new_len: usize,
    ) -> Result<(), EditorError> {
        let new_total = buf.len_bytes();
        if self.chunks.is_empty() || new_total == 0 {
            return self.rebuild_full(buf);
        }

        let old_edit_end = edit_start + old_len;
        let mut cur_off = 0usize;
        let mut first_idx = self.chunks.len().saturating_sub(1);
        let mut first_start = 0usize;
        for (i, ch) in self.chunks.iter().enumerate() {
            let ch_end = cur_off + ch.byte_len as usize;
            if edit_start < ch_end || (edit_start == ch_end && i + 1 == self.chunks.len()) {
                first_idx = i;
                first_start = cur_off;
                break;
            }
            cur_off = ch_end;
        }

        if first_idx > 0 && edit_start.saturating_sub(first_start) < BOUNDARY_GUARD_BYTES {
            first_idx -= 1;
            first_start -= self.chunks[first_idx].byte_len as usize;
        }

        let mut last_idx = first_idx;
        let mut scan_off = first_start;
        for (i, ch) in self.chunks.iter().enumerate().skip(first_idx) {
            let ch_end = scan_off + ch.byte_len as usize;
            last_idx = i;
            if old_edit_end <= ch_end {
                if i + 1 < self.chunks.len()
                    && ch_end.saturating_sub(old_edit_end) < BOUNDARY_GUARD_BYTES
                {
                    last_idx = i + 1;
                }
                break;
            }
            scan_off = ch_end;
        }

        let tail_old_start: usize = self.chunks[..=last_idx]
            .iter()
            .map(|c| c.byte_len as usize)
            .sum();
        let shift = new_len as isize - old_len as isize;
        let tail_new_start = (tail_old_start as isize + shift) as usize;
        let entry_state = self.chunks[first_idx].entry_state;

        let mut replacement = Vec::new();
        let mut pos = first_start;
        let mut state = entry_state;
        let mut k = last_idx + 1;
        let mut k_new_start = tail_new_start;
        let mut sync_splice_end = self.chunks.len();

        while pos < new_total {
            while k < self.chunks.len() && k_new_start < pos {
                k_new_start += self.chunks[k].byte_len as usize;
                k += 1;
            }
            if pos >= tail_new_start
                && k < self.chunks.len()
                && pos == k_new_start
                && state == self.chunks[k].entry_state
            {
                sync_splice_end = k;
                break;
            }

            let preferred = find_preferred_split(
                pos,
                tail_new_start,
                &self.chunks,
                k,
                k_new_start,
            );
            let (target, soft) = match preferred {
                Some(p) => (p, p),
                None => (TARGET_CHUNK_BYTES, SOFT_FALLBACK_BYTES),
            };

            let max_end = pos.saturating_add(MAX_CHUNK_BYTES).min(new_total);
            let (slice, actual_end) = buf.slice_bytes_capped(pos, max_end)?;
            if slice.is_empty() {
                break;
            }
            let (consumed, exit_state) = lex_chunk_choose_split_with(
                &slice,
                state,
                actual_end == new_total,
                target,
                soft,
            );
            let chunk_len = consumed.max(1);
            replacement.push(HighlightChunk {
                byte_len: chunk_len as u32,
                entry_state: state,
                exit_state,
            });
            state = exit_state;
            pos += chunk_len;
        }

        self.chunks.splice(first_idx..sync_splice_end, replacement);
        self.total_bytes = new_total;
        Ok(())
    }

    /// Applies a batch of non-overlapping pre-edit `(edit_start, old_len, new_len)` operations
    /// after `buf` has already been updated with all of them.
    pub fn apply_edits_batch(
        &mut self,
        buf: &TextBuffer,
        ops: &[(usize, usize, usize)],
    ) -> Result<(), EditorError> {
        if ops.is_empty() {
            return Ok(());
        }
        if ops.len() == 1 {
            let (s, o, n) = ops[0];
            return self.apply_edit(buf, s, o, n);
        }
        let new_total = buf.len_bytes();
        if self.chunks.is_empty() || new_total == 0 {
            return self.rebuild_full(buf);
        }

        let mut sorted = ops.to_vec();
        sorted.sort_by_key(|(s, o, _)| (*s, *o));

        struct Group {
            first_idx: usize,
            last_idx: usize,
            old_len: usize,
            new_len: usize,
        }

        let mut chunk_starts = Vec::with_capacity(self.chunks.len() + 1);
        let mut acc = 0usize;
        for ch in &self.chunks {
            chunk_starts.push(acc);
            acc += ch.byte_len as usize;
        }
        chunk_starts.push(acc);

        let mut groups: Vec<Group> = Vec::new();
        for (edit_start, old_len, new_len) in sorted {
            let old_end = edit_start + old_len;
            let mut f_idx = chunk_starts[..self.chunks.len()]
                .partition_point(|&s| s <= edit_start)
                .saturating_sub(1);
            if f_idx > 0 && edit_start.saturating_sub(chunk_starts[f_idx]) < BOUNDARY_GUARD_BYTES {
                f_idx -= 1;
            }
            let mut l_idx = chunk_starts[..self.chunks.len()]
                .partition_point(|&s| s < old_end)
                .saturating_sub(1)
                .max(f_idx);
            if l_idx + 1 < self.chunks.len()
                && chunk_starts[l_idx + 1].saturating_sub(old_end) < BOUNDARY_GUARD_BYTES
            {
                l_idx += 1;
            }
            if let Some(prev) = groups.last_mut() {
                if f_idx <= prev.last_idx + 1 {
                    prev.last_idx = prev.last_idx.max(l_idx);
                    prev.old_len += old_len;
                    prev.new_len += new_len;
                    continue;
                }
            }
            groups.push(Group {
                first_idx: f_idx,
                last_idx: l_idx,
                old_len,
                new_len,
            });
        }

        let mut idx_shift: isize = 0;
        let mut byte_delta: isize = 0;
        let mut g_idx = 0usize;

        while g_idx < groups.len() {
            let cur_first = (groups[g_idx].first_idx as isize + idx_shift) as usize;
            let first_new_start =
                (chunk_starts[groups[g_idx].first_idx] as isize + byte_delta) as usize;
            let entry_state = self.chunks[cur_first].entry_state;

            byte_delta += groups[g_idx].new_len as isize - groups[g_idx].old_len as isize;
            let mut tail_old_end = chunk_starts[groups[g_idx].last_idx + 1];
            let mut tail_new_start = (tail_old_end as isize + byte_delta) as usize;
            let mut k = (groups[g_idx].last_idx + 1).saturating_add_signed(idx_shift);
            let mut k_new_start = tail_new_start;
            let mut next_g = g_idx + 1;

            let mut replacement = Vec::new();
            let mut pos = first_new_start;
            let mut state = entry_state;
            let mut sync_splice_end = self.chunks.len();

            while pos < new_total {
                // Absorb any upcoming group before `pos` reaches its chunk window.
                while next_g < groups.len() {
                    let next_orig_first_pos =
                        (chunk_starts[groups[next_g].first_idx] as isize + byte_delta) as usize;
                    if pos.saturating_add(MAX_CHUNK_BYTES) >= next_orig_first_pos {
                        byte_delta +=
                            groups[next_g].new_len as isize - groups[next_g].old_len as isize;
                        tail_old_end = chunk_starts[groups[next_g].last_idx + 1];
                        tail_new_start = (tail_old_end as isize + byte_delta) as usize;
                        k = (groups[next_g].last_idx + 1).saturating_add_signed(idx_shift);
                        k_new_start = tail_new_start;
                        next_g += 1;
                    } else {
                        break;
                    }
                }

                let next_group_chunk_limit = if next_g < groups.len() {
                    (groups[next_g].first_idx as isize + idx_shift) as usize
                } else {
                    self.chunks.len()
                };

                while k < next_group_chunk_limit && k_new_start < pos {
                    k_new_start += self.chunks[k].byte_len as usize;
                    k += 1;
                }
                if pos >= tail_new_start
                    && k < next_group_chunk_limit
                    && pos == k_new_start
                    && state == self.chunks[k].entry_state
                {
                    sync_splice_end = k;
                    break;
                }

                let preferred = find_preferred_split_bounded(
                    pos,
                    tail_new_start,
                    &self.chunks,
                    k,
                    k_new_start,
                    next_group_chunk_limit,
                );
                let (target, soft) = match preferred {
                    Some(p) => (p, p),
                    None => (TARGET_CHUNK_BYTES, SOFT_FALLBACK_BYTES),
                };

                let max_end = pos.saturating_add(MAX_CHUNK_BYTES).min(new_total);
                let (slice, actual_end) = buf.slice_bytes_capped(pos, max_end)?;
                if slice.is_empty() {
                    break;
                }
                let (consumed, exit_state) = lex_chunk_choose_split_with(
                    &slice,
                    state,
                    actual_end == new_total,
                    target,
                    soft,
                );
                let chunk_len = consumed.max(1);
                replacement.push(HighlightChunk {
                    byte_len: chunk_len as u32,
                    entry_state: state,
                    exit_state,
                });
                state = exit_state;
                pos += chunk_len;
            }

            let old_spliced = sync_splice_end - cur_first;
            let rep_len = replacement.len();
            self.chunks.splice(cur_first..sync_splice_end, replacement);
            idx_shift += rep_len as isize - old_spliced as isize;
            g_idx = next_g;
        }

        self.total_bytes = new_total;
        Ok(())
    }

    pub fn query_range(
        &self,
        buf: &TextBuffer,
        start: usize,
        end: usize,
    ) -> Result<Vec<HighlightSpan>, EditorError> {
        let len = buf.len_bytes();
        if start > end {
            return Err(EditorError::InvalidRange { start, end });
        }
        if end > len {
            return Err(EditorError::OutOfBounds { offset: end, len });
        }
        if start == end || self.chunks.is_empty() {
            return Ok(Vec::new());
        }

        let mut spans: Vec<HighlightSpan> = Vec::new();
        let mut chunk_start = 0usize;
        let mut prev_exit_non_normal = false;
        for chunk in &self.chunks {
            let chunk_len = chunk.byte_len as usize;
            let chunk_end = chunk_start + chunk_len;
            if chunk_end <= start {
                chunk_start = chunk_end;
                prev_exit_non_normal =
                    !matches!(chunk.exit_state, LexState::Normal | LexState::NormalAfterFn);
                continue;
            }
            if chunk_start >= end {
                break;
            }
            let text = buf.slice_bytes(chunk_start..chunk_end)?;
            let mut chunk_spans = Vec::new();
            lex_str(&text, chunk.entry_state, chunk_start, &mut chunk_spans);
            for (idx, span) in chunk_spans.into_iter().enumerate() {
                if span.end <= start || span.start >= end {
                    continue;
                }
                let clipped = HighlightSpan {
                    start: span.start.max(start),
                    end: span.end.min(end),
                    kind: span.kind,
                };
                if idx == 0 && prev_exit_non_normal {
                    if let Some(last) = spans.last_mut() {
                        if last.end == clipped.start
                            && last.kind == clipped.kind
                            && matches!(last.kind, CaptureKind::Comment | CaptureKind::String)
                        {
                            last.end = clipped.end;
                            continue;
                        }
                    }
                }
                spans.push(clipped);
            }
            prev_exit_non_normal =
                !matches!(chunk.exit_state, LexState::Normal | LexState::NormalAfterFn);
            chunk_start = chunk_end;
        }
        Ok(spans)
    }
}

/// Full-file reference highlighter (single-pass, no chunking) for correctness oracle verification.
pub fn full_highlight(buf: &TextBuffer) -> Result<Vec<HighlightSpan>, EditorError> {
    let text = buf.to_text();
    let mut spans = Vec::new();
    lex_str(&text, LexState::Normal, 0, &mut spans);
    Ok(spans)
}

fn find_preferred_split(
    pos: usize,
    tail_new_start: usize,
    chunks: &[HighlightChunk],
    k: usize,
    k_new_start: usize,
) -> Option<usize> {
    find_preferred_split_bounded(pos, tail_new_start, chunks, k, k_new_start, chunks.len())
}

fn find_preferred_split_bounded(
    pos: usize,
    tail_new_start: usize,
    chunks: &[HighlightChunk],
    k: usize,
    k_new_start: usize,
    limit_k: usize,
) -> Option<usize> {
    let min_target = TARGET_CHUNK_BYTES / 2;
    let max_target = MAX_CHUNK_BYTES - 1024;
    if pos < tail_new_start {
        let d = tail_new_start - pos;
        if (min_target..=max_target).contains(&d) {
            return Some(d);
        }
    }
    let mut off = k_new_start;
    for chunk in chunks.iter().take(limit_k).skip(k) {
        off += chunk.byte_len as usize;
        if off > pos {
            let d = off - pos;
            if (min_target..=max_target).contains(&d) {
                return Some(d);
            }
            if d > max_target {
                break;
            }
        }
    }
    None
}

fn lex_chunk_choose_split_with(
    slice: &str,
    entry_state: LexState,
    is_eof: bool,
    target_split: usize,
    soft_fallback: usize,
) -> (usize, LexState) {
    if is_eof || slice.len() <= target_split {
        let mut dummy = Vec::new();
        let exit = lex_str(slice, entry_state, 0, &mut dummy);
        return (slice.len(), exit);
    }
    let mut dummy = Vec::new();
    let mut best_split: Option<(usize, LexState)> = None;
    lex_str_with_split(
        slice,
        entry_state,
        target_split,
        soft_fallback,
        &mut dummy,
        &mut best_split,
    );
    if let Some((split_at, exit)) = best_split {
        if split_at > 0 && slice.is_char_boundary(split_at) {
            return (split_at, exit);
        }
    }
    let exit = lex_str(slice, entry_state, 0, &mut dummy);
    (slice.len(), exit)
}

fn lex_str(
    src: &str,
    entry_state: LexState,
    base_offset: usize,
    out: &mut Vec<HighlightSpan>,
) -> LexState {
    let mut none = None;
    let st = lex_str_with_split(src, entry_state, usize::MAX, usize::MAX, out, &mut none);
    if base_offset > 0 {
        for s in out.iter_mut() {
            s.start += base_offset;
            s.end += base_offset;
        }
    }
    st
}

#[inline]
fn can_split_in_non_normal(bytes: &[u8], i: usize, state: LexState) -> bool {
    if i == 0 || i >= bytes.len() {
        return false;
    }
    match state {
        LexState::String { escaped }
        | LexState::ByteString { escaped }
        | LexState::CString { escaped } => !escaped && bytes[i - 1] != b'\\',
        LexState::LineComment | LexState::BlockComment { .. } => {
            bytes[i - 1] != b'*' && bytes[i - 1] != b'/'
        }
        LexState::RawString { .. }
        | LexState::RawByteString { .. }
        | LexState::RawCString { .. } => bytes[i - 1] != b'"' && bytes[i - 1] != b'#',
        LexState::Normal | LexState::NormalAfterFn => false,
    }
}

fn lex_str_with_split(
    src: &str,
    mut state: LexState,
    target_split: usize,
    soft_fallback: usize,
    out: &mut Vec<HighlightSpan>,
    split_out: &mut Option<(usize, LexState)>,
) -> LexState {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        match state {
            LexState::LineComment => {
                let start = i;
                while i < len && bytes[i] != b'\n' {
                    if split_out.is_none()
                        && i >= target_split
                        && src.is_char_boundary(i)
                        && can_split_in_non_normal(bytes, i, LexState::LineComment)
                    {
                        if i > start {
                            push_merged(out, start, i, CaptureKind::Comment);
                        }
                        *split_out = Some((i, LexState::LineComment));
                        return LexState::LineComment;
                    }
                    i += 1;
                }
                if i > start {
                    push_merged(out, start, i, CaptureKind::Comment);
                }
                if i < len && bytes[i] == b'\n' {
                    i += 1;
                    state = LexState::Normal;
                    if split_out.is_none() && i < len && i >= target_split {
                        *split_out = Some((i, state));
                        return state;
                    }
                }
            }
            LexState::BlockComment { mut depth } => {
                let start = i;
                while i < len {
                    if split_out.is_none()
                        && i >= target_split
                        && src.is_char_boundary(i)
                        && can_split_in_non_normal(bytes, i, LexState::BlockComment { depth })
                    {
                        if i > start {
                            push_merged(out, start, i, CaptureKind::Comment);
                        }
                        let st = LexState::BlockComment { depth };
                        *split_out = Some((i, st));
                        return st;
                    }
                    if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            state = LexState::Normal;
                            break;
                        }
                    } else {
                        let ch_len = utf8_char_len(bytes[i]);
                        i = (i + ch_len).min(len);
                    }
                }
                if i > start {
                    push_merged(out, start, i, CaptureKind::Comment);
                }
                if depth > 0 {
                    state = LexState::BlockComment { depth };
                } else if split_out.is_none() && i < len && i >= target_split {
                    *split_out = Some((i, state));
                    return state;
                }
            }
            LexState::String { mut escaped }
            | LexState::ByteString { mut escaped }
            | LexState::CString { mut escaped } => {
                let kind_tag = match state {
                    LexState::String { .. } => 0u8,
                    LexState::ByteString { .. } => 1u8,
                    _ => 2u8,
                };
                let start = i;
                let mut closed = false;
                while i < len {
                    let cur_st = match kind_tag {
                        0 => LexState::String { escaped },
                        1 => LexState::ByteString { escaped },
                        _ => LexState::CString { escaped },
                    };
                    if split_out.is_none()
                        && i >= target_split
                        && src.is_char_boundary(i)
                        && can_split_in_non_normal(bytes, i, cur_st)
                    {
                        if i > start {
                            push_merged(out, start, i, CaptureKind::String);
                        }
                        *split_out = Some((i, cur_st));
                        return cur_st;
                    }
                    if escaped {
                        let ch_len = utf8_char_len(bytes[i]);
                        i = (i + ch_len).min(len);
                        escaped = false;
                    } else if bytes[i] == b'\\' {
                        escaped = true;
                        i += 1;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        closed = true;
                        break;
                    } else {
                        let ch_len = utf8_char_len(bytes[i]);
                        i = (i + ch_len).min(len);
                    }
                }
                if i > start {
                    push_merged(out, start, i, CaptureKind::String);
                }
                if closed {
                    state = LexState::Normal;
                    if split_out.is_none() && i < len && i >= target_split {
                        *split_out = Some((i, state));
                        return state;
                    }
                } else {
                    state = match kind_tag {
                        0 => LexState::String { escaped },
                        1 => LexState::ByteString { escaped },
                        _ => LexState::CString { escaped },
                    };
                }
            }
            LexState::RawString { hashes }
            | LexState::RawByteString { hashes }
            | LexState::RawCString { hashes } => {
                let start = i;
                let mut closed = false;
                while i < len {
                    if split_out.is_none()
                        && i >= target_split
                        && src.is_char_boundary(i)
                        && can_split_in_non_normal(bytes, i, state)
                    {
                        if i > start {
                            push_merged(out, start, i, CaptureKind::String);
                        }
                        *split_out = Some((i, state));
                        return state;
                    }
                    if bytes[i] == b'"' {
                        let mut matched = 0u16;
                        while matched < hashes && i + 1 + (matched as usize) < len {
                            if bytes[i + 1 + matched as usize] == b'#' {
                                matched += 1;
                            } else {
                                break;
                            }
                        }
                        if matched == hashes {
                            i += 1 + hashes as usize;
                            closed = true;
                            break;
                        }
                        i += 1;
                    } else {
                        let ch_len = utf8_char_len(bytes[i]);
                        i = (i + ch_len).min(len);
                    }
                }
                if i > start {
                    push_merged(out, start, i, CaptureKind::String);
                }
                if closed {
                    state = LexState::Normal;
                    if split_out.is_none() && i < len && i >= target_split {
                        *split_out = Some((i, state));
                        return state;
                    }
                }
            }
            LexState::Normal | LexState::NormalAfterFn => {
                let after_fn = matches!(state, LexState::NormalAfterFn);

                if bytes[i].is_ascii_whitespace() {
                    let mut had_nl = false;
                    while i < len && bytes[i].is_ascii_whitespace() {
                        if bytes[i] == b'\n' {
                            had_nl = true;
                        }
                        i += 1;
                    }
                    if split_out.is_none()
                        && i < len
                        && ((i >= target_split && !after_fn && had_nl) || i >= soft_fallback)
                    {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                // Line comment //
                if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                    let start = i;
                    i += 2;
                    while i < len && bytes[i] != b'\n' {
                        if split_out.is_none()
                            && i >= target_split
                            && src.is_char_boundary(i)
                            && can_split_in_non_normal(bytes, i, LexState::LineComment)
                        {
                            push_merged(out, start, i, CaptureKind::Comment);
                            *split_out = Some((i, LexState::LineComment));
                            return LexState::LineComment;
                        }
                        i += 1;
                    }
                    push_merged(out, start, i, CaptureKind::Comment);
                    if i < len && bytes[i] == b'\n' {
                        i += 1;
                        state = LexState::Normal;
                    } else {
                        state = LexState::LineComment;
                    }
                    if split_out.is_none()
                        && i < len
                        && i >= target_split
                        && matches!(state, LexState::Normal)
                    {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                // Block comment /*
                if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    let start = i;
                    i += 2;
                    let mut depth = 1u32;
                    while i < len && depth > 0 {
                        if split_out.is_none()
                            && i >= target_split
                            && src.is_char_boundary(i)
                            && can_split_in_non_normal(bytes, i, LexState::BlockComment { depth })
                        {
                            push_merged(out, start, i, CaptureKind::Comment);
                            let st = LexState::BlockComment { depth };
                            *split_out = Some((i, st));
                            return st;
                        }
                        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                            depth += 1;
                            i += 2;
                        } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                            depth -= 1;
                            i += 2;
                        } else {
                            let ch_len = utf8_char_len(bytes[i]);
                            i = (i + ch_len).min(len);
                        }
                    }
                    push_merged(out, start, i, CaptureKind::Comment);
                    state = if depth > 0 {
                        LexState::BlockComment { depth }
                    } else {
                        LexState::Normal
                    };
                    if split_out.is_none()
                        && i < len
                        && i >= target_split
                        && matches!(state, LexState::Normal)
                    {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                // Attribute #[...] or #![...]
                if bytes[i] == b'#' {
                    if let Some(attr_end) = try_scan_attribute(bytes, i) {
                        out.push(HighlightSpan {
                            start: i,
                            end: attr_end,
                            kind: CaptureKind::Attribute,
                        });
                        i = attr_end;
                        state = LexState::Normal;
                        if split_out.is_none() && i < len && i >= target_split {
                            *split_out = Some((i, state));
                            return state;
                        }
                        continue;
                    }
                    out.push(HighlightSpan {
                        start: i,
                        end: i + 1,
                        kind: CaptureKind::Punctuation,
                    });
                    i += 1;
                    state = LexState::Normal;
                    if split_out.is_none() && i < len && i >= soft_fallback {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                // Raw string / Raw byte string / Raw c-string
                if let Some((prefix_end, raw_state)) = try_match_raw_string_start(bytes, i) {
                    let start = i;
                    i = prefix_end;
                    let hashes = match raw_state {
                        LexState::RawString { hashes }
                        | LexState::RawByteString { hashes }
                        | LexState::RawCString { hashes } => hashes,
                        _ => 0,
                    };
                    let mut closed = false;
                    while i < len {
                        if split_out.is_none()
                            && i >= target_split
                            && src.is_char_boundary(i)
                            && can_split_in_non_normal(bytes, i, raw_state)
                        {
                            push_merged(out, start, i, CaptureKind::String);
                            *split_out = Some((i, raw_state));
                            return raw_state;
                        }
                        if bytes[i] == b'"' {
                            let mut matched = 0u16;
                            while matched < hashes && i + 1 + (matched as usize) < len {
                                if bytes[i + 1 + matched as usize] == b'#' {
                                    matched += 1;
                                } else {
                                    break;
                                }
                            }
                            if matched == hashes {
                                i += 1 + hashes as usize;
                                closed = true;
                                break;
                            }
                            i += 1;
                        } else {
                            let ch_len = utf8_char_len(bytes[i]);
                            i = (i + ch_len).min(len);
                        }
                    }
                    push_merged(out, start, i, CaptureKind::String);
                    state = if closed { LexState::Normal } else { raw_state };
                    if split_out.is_none()
                        && i < len
                        && i >= target_split
                        && matches!(state, LexState::Normal)
                    {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                // Byte string b"..." / C string c"..." / Byte char b'...'
                if (bytes[i] == b'b' || bytes[i] == b'c') && i + 1 < len && bytes[i + 1] == b'"' {
                    let is_byte = bytes[i] == b'b';
                    let start = i;
                    i += 2;
                    let mut escaped = false;
                    let mut closed = false;
                    while i < len {
                        let cur_st = if is_byte {
                            LexState::ByteString { escaped }
                        } else {
                            LexState::CString { escaped }
                        };
                        if split_out.is_none()
                            && i >= target_split
                            && src.is_char_boundary(i)
                            && can_split_in_non_normal(bytes, i, cur_st)
                        {
                            push_merged(out, start, i, CaptureKind::String);
                            *split_out = Some((i, cur_st));
                            return cur_st;
                        }
                        if escaped {
                            let ch_len = utf8_char_len(bytes[i]);
                            i = (i + ch_len).min(len);
                            escaped = false;
                        } else if bytes[i] == b'\\' {
                            escaped = true;
                            i += 1;
                        } else if bytes[i] == b'"' {
                            i += 1;
                            closed = true;
                            break;
                        } else {
                            let ch_len = utf8_char_len(bytes[i]);
                            i = (i + ch_len).min(len);
                        }
                    }
                    push_merged(out, start, i, CaptureKind::String);
                    state = if closed {
                        LexState::Normal
                    } else if is_byte {
                        LexState::ByteString { escaped }
                    } else {
                        LexState::CString { escaped }
                    };
                    if split_out.is_none()
                        && i < len
                        && i >= target_split
                        && matches!(state, LexState::Normal)
                    {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                if bytes[i] == b'b' && i + 1 < len && bytes[i + 1] == b'\'' {
                    if let Some(end) = try_scan_char_literal(bytes, i + 1) {
                        out.push(HighlightSpan {
                            start: i,
                            end,
                            kind: CaptureKind::String,
                        });
                        i = end;
                        state = LexState::Normal;
                        if split_out.is_none() && i < len && i >= soft_fallback {
                            *split_out = Some((i, state));
                            return state;
                        }
                        continue;
                    }
                }

                // Normal string "..."
                if bytes[i] == b'"' {
                    let start = i;
                    i += 1;
                    let mut escaped = false;
                    let mut closed = false;
                    while i < len {
                        let cur_st = LexState::String { escaped };
                        if split_out.is_none()
                            && i >= target_split
                            && src.is_char_boundary(i)
                            && can_split_in_non_normal(bytes, i, cur_st)
                        {
                            push_merged(out, start, i, CaptureKind::String);
                            *split_out = Some((i, cur_st));
                            return cur_st;
                        }
                        if escaped {
                            let ch_len = utf8_char_len(bytes[i]);
                            i = (i + ch_len).min(len);
                            escaped = false;
                        } else if bytes[i] == b'\\' {
                            escaped = true;
                            i += 1;
                        } else if bytes[i] == b'"' {
                            i += 1;
                            closed = true;
                            break;
                        } else {
                            let ch_len = utf8_char_len(bytes[i]);
                            i = (i + ch_len).min(len);
                        }
                    }
                    push_merged(out, start, i, CaptureKind::String);
                    state = if closed {
                        LexState::Normal
                    } else {
                        LexState::String { escaped }
                    };
                    if split_out.is_none()
                        && i < len
                        && i >= target_split
                        && matches!(state, LexState::Normal)
                    {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                // Char literal vs lifetime '...'
                if bytes[i] == b'\'' {
                    if let Some(end) = try_scan_char_literal(bytes, i) {
                        out.push(HighlightSpan {
                            start: i,
                            end,
                            kind: CaptureKind::String,
                        });
                        i = end;
                        state = LexState::Normal;
                        if split_out.is_none() && i < len && i >= soft_fallback {
                            *split_out = Some((i, state));
                            return state;
                        }
                        continue;
                    }
                    if i + 1 < len && is_ident_start_byte(bytes[i + 1]) {
                        let start = i;
                        i += 1;
                        while i < len && is_ident_continue_byte(bytes[i]) {
                            i += 1;
                        }
                        out.push(HighlightSpan {
                            start,
                            end: i,
                            kind: CaptureKind::Lifetime,
                        });
                        state = LexState::Normal;
                        if split_out.is_none() && i < len && i >= soft_fallback {
                            *split_out = Some((i, state));
                            return state;
                        }
                        continue;
                    }
                    out.push(HighlightSpan {
                        start: i,
                        end: i + 1,
                        kind: CaptureKind::Punctuation,
                    });
                    i += 1;
                    state = LexState::Normal;
                    if split_out.is_none() && i < len && i >= soft_fallback {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                // Numbers
                if bytes[i].is_ascii_digit() {
                    let start = i;
                    i = scan_number(bytes, i);
                    out.push(HighlightSpan {
                        start,
                        end: i,
                        kind: CaptureKind::Number,
                    });
                    state = LexState::Normal;
                    if split_out.is_none() && i < len && i >= soft_fallback {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                // Raw identifier r#ident
                if i + 2 < len
                    && bytes[i] == b'r'
                    && bytes[i + 1] == b'#'
                    && is_ident_start_byte(bytes[i + 2])
                {
                    let start = i;
                    i += 2;
                    while i < len && is_ident_continue_byte(bytes[i]) {
                        i += 1;
                    }
                    let (is_call, lookahead_in_slice) = lookahead_is_call_checked(bytes, i);
                    let kind = if after_fn || is_call {
                        CaptureKind::Function
                    } else {
                        CaptureKind::Identifier
                    };
                    out.push(HighlightSpan {
                        start,
                        end: i,
                        kind,
                    });
                    state = LexState::Normal;
                    if split_out.is_none()
                        && i < len
                        && i >= soft_fallback
                        && lookahead_in_slice
                    {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                // Identifiers, keywords, booleans, types, functions, macros
                if is_ident_start_byte(bytes[i]) {
                    let start = i;
                    while i < len && is_ident_continue_byte(bytes[i]) {
                        let ch_len = utf8_char_len(bytes[i]);
                        i = (i + ch_len).min(len);
                    }
                    let word = &src[start..i];
                    if word != "macro_rules"
                        && i < len
                        && bytes[i] == b'!'
                        && (i + 1 >= len || bytes[i + 1] != b'=')
                    {
                        i += 1;
                        out.push(HighlightSpan {
                            start,
                            end: i,
                            kind: CaptureKind::Macro,
                        });
                        state = LexState::Normal;
                        if split_out.is_none() && i < len && i >= soft_fallback {
                            *split_out = Some((i, state));
                            return state;
                        }
                        continue;
                    }

                    let (is_call, lookahead_in_slice) = lookahead_is_call_checked(bytes, i);
                    let mut next_after_fn = false;
                    let kind = if is_keyword(word) {
                        next_after_fn = word == "fn";
                        CaptureKind::Keyword
                    } else if word == "true" || word == "false" {
                        CaptureKind::Boolean
                    } else if is_primitive_type(word) {
                        CaptureKind::Type
                    } else if after_fn || is_call {
                        CaptureKind::Function
                    } else if is_pascal_type(word) {
                        CaptureKind::Type
                    } else {
                        CaptureKind::Identifier
                    };
                    out.push(HighlightSpan {
                        start,
                        end: i,
                        kind,
                    });
                    state = if next_after_fn {
                        LexState::NormalAfterFn
                    } else {
                        LexState::Normal
                    };
                    let safe_ident_split = next_after_fn
                        || kind != CaptureKind::Identifier
                        || lookahead_in_slice;
                    if split_out.is_none()
                        && i < len
                        && i >= soft_fallback
                        && safe_ident_split
                    {
                        *split_out = Some((i, state));
                        return state;
                    }
                    continue;
                }

                // Multi-char operators & punctuation
                let (tok_end, kind) = scan_operator_or_punct(bytes, i);
                let is_safe_punct = kind == CaptureKind::Punctuation
                    && matches!(bytes[i], b';' | b',' | b'{' | b'}' | b')');
                out.push(HighlightSpan {
                    start: i,
                    end: tok_end,
                    kind,
                });
                i = tok_end;
                state = LexState::Normal;
                if split_out.is_none()
                    && i < len
                    && ((i >= target_split && is_safe_punct) || i >= soft_fallback)
                {
                    *split_out = Some((i, state));
                    return state;
                }
            }
        }
    }

    state
}

#[inline]
fn push_merged(out: &mut Vec<HighlightSpan>, start: usize, end: usize, kind: CaptureKind) {
    out.push(HighlightSpan { start, end, kind });
}

#[inline]
fn utf8_char_len(first_byte: u8) -> usize {
    if first_byte < 0x80 {
        1
    } else if (first_byte & 0xE0) == 0xC0 {
        2
    } else if (first_byte & 0xF0) == 0xE0 {
        3
    } else {
        4
    }
}

fn try_match_raw_string_start(bytes: &[u8], i: usize) -> Option<(usize, LexState)> {
    let len = bytes.len();
    let (prefix_len, kind) = if i + 1 < len && bytes[i] == b'r' {
        (1, 0u8)
    } else if i + 2 < len && bytes[i] == b'b' && bytes[i + 1] == b'r' {
        (2, 1u8)
    } else if i + 2 < len && bytes[i] == b'c' && bytes[i + 1] == b'r' {
        (2, 2u8)
    } else {
        return None;
    };

    let mut j = i + prefix_len;
    let mut hashes = 0u16;
    while j < len && bytes[j] == b'#' {
        hashes = hashes.saturating_add(1);
        j += 1;
    }
    if j < len && bytes[j] == b'"' {
        let st = match kind {
            0 => LexState::RawString { hashes },
            1 => LexState::RawByteString { hashes },
            _ => LexState::RawCString { hashes },
        };
        Some((j + 1, st))
    } else {
        None
    }
}

fn try_scan_char_literal(bytes: &[u8], quote_idx: usize) -> Option<usize> {
    let len = bytes.len();
    if quote_idx >= len || bytes[quote_idx] != b'\'' {
        return None;
    }
    let mut i = quote_idx + 1;
    if i >= len {
        return None;
    }
    if bytes[i] == b'\\' {
        i += 1;
        if i >= len {
            return None;
        }
        if bytes[i] == b'u' && i + 1 < len && bytes[i + 1] == b'{' {
            i += 2;
            while i < len && bytes[i] != b'}' && bytes[i] != b'\n' && bytes[i] != b'\'' {
                i += 1;
            }
            if i >= len || bytes[i] != b'}' {
                return None;
            }
            i += 1;
        } else if bytes[i] == b'x' {
            i += 1;
            for _ in 0..2 {
                if i < len && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                } else {
                    return None;
                }
            }
        } else {
            let ch_len = utf8_char_len(bytes[i]);
            i = (i + ch_len).min(len);
        }
        if i < len && bytes[i] == b'\'' {
            return Some(i + 1);
        }
        return None;
    }

    if bytes[i] == b'\'' || bytes[i] == b'\n' || bytes[i] == b'\r' {
        return None;
    }
    let ch_len = utf8_char_len(bytes[i]);
    i += ch_len;
    if i < len && bytes[i] == b'\'' {
        Some(i + 1)
    } else {
        None
    }
}

fn try_scan_attribute(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    let mut i = start + 1;
    if i < len && bytes[i] == b'!' {
        i += 1;
    }
    if i >= len || bytes[i] != b'[' {
        return None;
    }
    i += 1;
    let mut depth = 1usize;
    let limit = (start + 1024).min(len);
    let mut in_str = false;
    let mut esc = false;
    while i < limit {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => {
                in_str = true;
                i += 1;
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'\n' | b'\r' => return None,
            _ => i += 1,
        }
    }
    None
}

fn scan_number(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    let mut i = start;
    if bytes[i] == b'0' && i + 1 < len {
        match bytes[i + 1] {
            b'x' | b'X' => {
                i += 2;
                while i < len && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
                    i += 1;
                }
                return scan_number_suffix(bytes, i);
            }
            b'o' | b'O' => {
                i += 2;
                while i < len && (matches!(bytes[i], b'0'..=b'7' | b'_')) {
                    i += 1;
                }
                return scan_number_suffix(bytes, i);
            }
            b'b' | b'B' => {
                i += 2;
                while i < len && (matches!(bytes[i], b'0' | b'1' | b'_')) {
                    i += 1;
                }
                return scan_number_suffix(bytes, i);
            }
            _ => {}
        }
    }
    while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        i += 1;
    }
    if i + 1 < len && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
        i += 1;
        while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < len && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        if j < len && bytes[j].is_ascii_digit() {
            i = j;
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                i += 1;
            }
        }
    }
    scan_number_suffix(bytes, i)
}

fn scan_number_suffix(bytes: &[u8], mut i: usize) -> usize {
    if i < bytes.len() && is_ident_start_byte(bytes[i]) {
        while i < bytes.len() && is_ident_continue_byte(bytes[i]) {
            i += 1;
        }
    }
    i
}

#[inline]
fn is_ident_start_byte(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

#[inline]
fn is_ident_continue_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

#[inline]
fn lookahead_is_call_checked(bytes: &[u8], mut i: usize) -> (bool, bool) {
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i >= bytes.len() {
        (false, false)
    } else {
        (bytes[i] == b'(', true)
    }
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "macro_rules"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "try"
            | "type"
            | "union"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "yield"
    )
}

fn is_primitive_type(word: &str) -> bool {
    matches!(
        word,
        "bool"
            | "char"
            | "str"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
            | "Self"
    )
}

fn is_pascal_type(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_uppercase() {
        return false;
    }
    let mut has_rest = false;
    for ch in chars {
        has_rest = true;
        if ch.is_ascii_lowercase() {
            return true;
        }
    }
    !has_rest
}

fn scan_operator_or_punct(bytes: &[u8], i: usize) -> (usize, CaptureKind) {
    let rem = &bytes[i..];
    if rem.starts_with(b"..=") || rem.starts_with(b"<<=") || rem.starts_with(b">>=") {
        return (i + 3, CaptureKind::Operator);
    }
    if rem.starts_with(b"->")
        || rem.starts_with(b"=>")
        || rem.starts_with(b"::")
        || rem.starts_with(b"..")
        || rem.starts_with(b"<<")
        || rem.starts_with(b">>")
        || rem.starts_with(b"==")
        || rem.starts_with(b"!=")
        || rem.starts_with(b"<=")
        || rem.starts_with(b">=")
        || rem.starts_with(b"&&")
        || rem.starts_with(b"||")
        || rem.starts_with(b"+=")
        || rem.starts_with(b"-=")
        || rem.starts_with(b"*=")
        || rem.starts_with(b"/=")
        || rem.starts_with(b"%=")
        || rem.starts_with(b"&=")
        || rem.starts_with(b"|=")
        || rem.starts_with(b"^=")
    {
        return (i + 2, CaptureKind::Operator);
    }
    let b = bytes[i];
    if matches!(
        b,
        b'+' | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'!'
            | b'='
            | b'<'
            | b'>'
            | b'&'
            | b'|'
            | b'^'
            | b'~'
            | b'?'
            | b'@'
    ) {
        return (i + 1, CaptureKind::Operator);
    }
    let ch_len = utf8_char_len(b);
    ((i + ch_len).min(bytes.len()), CaptureKind::Punctuation)
}
