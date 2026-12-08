use crate::buffer::TextBuffer;
use crate::config::EditorConfig;
use crate::error::EditorError;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }

    pub fn caret(pos: usize) -> Self {
        Self {
            anchor: pos,
            head: pos,
        }
    }

    #[inline]
    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }

    #[inline]
    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    #[inline]
    pub fn is_reversed(&self) -> bool {
        self.head < self.anchor
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditOp {
    pub range: Range<usize>,
    pub text: String,
}

impl EditOp {
    pub fn new(range: Range<usize>, text: impl Into<String>) -> Self {
        Self {
            range,
            text: text.into(),
        }
    }
}

pub struct CursorSet;

impl CursorSet {
    /// Deterministic normalization policy:
    /// 1. Sort by `(start, end, original_index)`.
    /// 2. Collapse duplicate empty carets at the same offset.
    /// 3. Merge overlapping selections (`next.start < cur.end`) to `[min_start, max_end]`.
    pub fn normalize(selections: &[Selection]) -> Vec<Selection> {
        if selections.is_empty() {
            return Vec::new();
        }
        let mut indexed: Vec<(usize, Selection)> = selections.iter().copied().enumerate().collect();
        indexed.sort_by_key(|(idx, s)| (s.start(), s.end(), *idx));

        let mut out: Vec<Selection> = Vec::with_capacity(indexed.len());
        for (_, next) in indexed {
            if let Some(cur) = out.last_mut() {
                if cur.is_empty() && next.is_empty() && cur.start() == next.start() {
                    continue;
                }
                if next.start() < cur.end() {
                    let min_start = cur.start().min(next.start());
                    let max_end = cur.end().max(next.end());
                    *cur = if cur.is_reversed() && next.is_reversed() {
                        Selection::new(max_end, min_start)
                    } else {
                        Selection::new(min_start, max_end)
                    };
                    continue;
                }
            }
            out.push(next);
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    pub ops: Vec<EditOp>,
    pub before_cursors: Vec<Selection>,
    pub after_cursors: Vec<Selection>,
}

#[derive(Debug, Clone)]
pub struct Document {
    buffer: TextBuffer,
    cursors: Vec<Selection>,
    revision: u64,
    undo_stack: Vec<Transaction>,
    redo_stack: Vec<Transaction>,
    max_cursors: usize,
    max_insert_bytes: usize,
    file_limit_bytes: usize,
}

impl Document {
    pub fn new(buffer: TextBuffer, config: &EditorConfig) -> Self {
        Self {
            buffer,
            cursors: vec![Selection::caret(0)],
            revision: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_cursors: config.max_cursors,
            max_insert_bytes: config.max_insert_bytes,
            file_limit_bytes: config.file_limit_bytes,
        }
    }

    pub fn from_str_with_config(text: &str, config: &EditorConfig) -> Self {
        Self::new(TextBuffer::from_str(text), config)
    }

    pub fn buffer(&self) -> &TextBuffer {
        &self.buffer
    }

    pub fn cursors(&self) -> &[Selection] {
        &self.cursors
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }

    pub fn set_cursors(&mut self, selections: Vec<Selection>) -> Result<(), EditorError> {
        if selections.len() > self.max_cursors {
            return Err(EditorError::TooManyCursors {
                count: selections.len(),
                max: self.max_cursors,
            });
        }
        for sel in &selections {
            self.buffer.validate_char_boundary(sel.anchor)?;
            self.buffer.validate_char_boundary(sel.head)?;
        }
        self.cursors = CursorSet::normalize(&selections);
        Ok(())
    }

    /// Atomically validates and applies non-overlapping `ops` in a single transaction.
    /// On any validation failure, leaves `buffer`, `cursors`, and `revision` untouched.
    pub fn apply_edits(
        &mut self,
        ops: &[EditOp],
        post_cursors: Option<Vec<Selection>>,
    ) -> Result<u64, EditorError> {
        if ops.len() > self.max_cursors {
            return Err(EditorError::TooManyCursors {
                count: ops.len(),
                max: self.max_cursors,
            });
        }

        let mut total_insert = 0usize;
        let mut total_delete = 0usize;
        for op in ops {
            self.buffer.validate_range(&op.range)?;
            total_insert = total_insert
                .checked_add(op.text.len())
                .ok_or(EditorError::InsertTooLarge {
                    bytes: usize::MAX,
                    max: self.max_insert_bytes,
                })?;
            total_delete += op.range.end - op.range.start;
        }
        if total_insert > self.max_insert_bytes {
            return Err(EditorError::InsertTooLarge {
                bytes: total_insert,
                max: self.max_insert_bytes,
            });
        }

        let new_len = self
            .buffer
            .len_bytes()
            .checked_sub(total_delete)
            .and_then(|v| v.checked_add(total_insert))
            .ok_or(EditorError::InsertTooLarge {
                bytes: usize::MAX,
                max: self.file_limit_bytes,
            })?;
        if new_len > self.file_limit_bytes {
            return Err(EditorError::InsertTooLarge {
                bytes: new_len,
                max: self.file_limit_bytes,
            });
        }

        let mut sorted: Vec<EditOp> = ops.to_vec();
        sorted.sort_by_key(|op| (op.range.start, op.range.end));
        for pair in sorted.windows(2) {
            let prev = &pair[0];
            let curr = &pair[1];
            if curr.range.start < prev.range.end
                || (curr.range.start == prev.range.start
                    && curr.range.is_empty()
                    && prev.range.is_empty())
            {
                return Err(EditorError::InvalidRange {
                    start: curr.range.start,
                    end: prev.range.end,
                });
            }
        }

        let resolved_post = match post_cursors {
            Some(post) => {
                if post.len() > self.max_cursors {
                    return Err(EditorError::TooManyCursors {
                        count: post.len(),
                        max: self.max_cursors,
                    });
                }
                for sel in &post {
                    validate_post_offset(&self.buffer, &sorted, new_len, sel.anchor)?;
                    validate_post_offset(&self.buffer, &sorted, new_len, sel.head)?;
                }
                CursorSet::normalize(&post)
            }
            None => {
                let remapped: Vec<Selection> = self
                    .cursors
                    .iter()
                    .map(|sel| {
                        Selection::new(
                            remap_offset(sel.anchor, &sorted),
                            remap_offset(sel.head, &sorted),
                        )
                    })
                    .collect();
                CursorSet::normalize(&remapped)
            }
        };

        // Pre-build inverse operations before mutating buffer
        let mut inverse_ops = Vec::with_capacity(sorted.len());
        let mut delta = 0isize;
        for op in &sorted {
            let old_text = self.buffer.slice_bytes(op.range.clone())?;
            let new_start = (op.range.start as isize + delta) as usize;
            let new_end = new_start + op.text.len();
            inverse_ops.push(EditOp {
                range: new_start..new_end,
                text: old_text,
            });
            delta += op.text.len() as isize - (op.range.end - op.range.start) as isize;
        }

        let before_cursors = self.cursors.clone();

        // Apply in reverse document order so earlier offsets remain valid
        for op in sorted.iter().rev() {
            self.buffer.replace(op.range.clone(), &op.text)?;
        }

        self.cursors = resolved_post;
        self.revision += 1;
        self.undo_stack.push(Transaction {
            ops: inverse_ops,
            before_cursors,
            after_cursors: self.cursors.clone(),
        });
        self.redo_stack.clear();

        Ok(self.revision)
    }

    pub fn insert_at_cursors(&mut self, text: &str) -> Result<u64, EditorError> {
        if self.cursors.is_empty() {
            return Ok(self.revision);
        }
        let normalized = CursorSet::normalize(&self.cursors);
        let mut ops = Vec::with_capacity(normalized.len());
        let mut post = Vec::with_capacity(normalized.len());
        let mut delta = 0isize;

        for sel in &normalized {
            let start = sel.start();
            let end = sel.end();
            let new_start = (start as isize + delta) as usize;
            let caret = new_start + text.len();
            ops.push(EditOp::new(start..end, text));
            post.push(Selection::caret(caret));
            delta += text.len() as isize - (end - start) as isize;
        }

        self.apply_edits(&ops, Some(post))
    }

    pub fn delete_at_cursors(&mut self) -> Result<u64, EditorError> {
        if self.cursors.is_empty() {
            return Ok(self.revision);
        }
        let normalized = CursorSet::normalize(&self.cursors);
        let mut raw_ranges: Vec<Range<usize>> = Vec::with_capacity(normalized.len());

        for sel in &normalized {
            if !sel.is_empty() {
                raw_ranges.push(sel.start()..sel.end());
            } else if sel.start() > 0 {
                let end = sel.start();
                let mut start = end - 1;
                while start > 0 && !self.buffer.is_char_boundary(start) {
                    start -= 1;
                }
                raw_ranges.push(start..end);
            } else {
                raw_ranges.push(0..0);
            }
        }

        // Merge overlapping/duplicate delete ranges while keeping carets mapped
        raw_ranges.sort_by_key(|r| (r.start, r.end));
        let mut merged_ops: Vec<EditOp> = Vec::with_capacity(raw_ranges.len());
        for r in raw_ranges {
            if let Some(last) = merged_ops.last_mut() {
                if r.start < last.range.end || (r.is_empty() && last.range.is_empty() && r.start == last.range.start) {
                    last.range.end = last.range.end.max(r.end);
                    continue;
                }
            }
            merged_ops.push(EditOp::new(r, ""));
        }

        let mut post = Vec::with_capacity(merged_ops.len());
        let mut deleted_so_far = 0usize;
        for op in &merged_ops {
            let new_pos = op.range.start - deleted_so_far;
            post.push(Selection::caret(new_pos));
            deleted_so_far += op.range.end - op.range.start;
        }

        self.apply_edits(&merged_ops, Some(post))
    }

    pub fn undo(&mut self) -> Result<u64, EditorError> {
        let tx = self
            .undo_stack
            .pop()
            .ok_or(EditorError::NoTransactionToUndo)?;

        let mut redo_ops = Vec::with_capacity(tx.ops.len());
        let mut delta = 0isize;
        for inv in &tx.ops {
            let cur_text = self.buffer.slice_bytes(inv.range.clone())?;
            let orig_start = (inv.range.start as isize + delta) as usize;
            let orig_end = orig_start + inv.text.len();
            redo_ops.push(EditOp {
                range: orig_start..orig_end,
                text: cur_text,
            });
            delta += inv.text.len() as isize - (inv.range.end - inv.range.start) as isize;
        }

        for inv in tx.ops.iter().rev() {
            self.buffer.replace(inv.range.clone(), &inv.text)?;
        }

        self.cursors = tx.before_cursors.clone();
        self.revision += 1;
        self.redo_stack.push(Transaction {
            ops: redo_ops,
            before_cursors: tx.after_cursors,
            after_cursors: tx.before_cursors,
        });
        Ok(self.revision)
    }

    pub fn redo(&mut self) -> Result<u64, EditorError> {
        let tx = self
            .redo_stack
            .pop()
            .ok_or(EditorError::NoTransactionToRedo)?;

        let mut undo_ops = Vec::with_capacity(tx.ops.len());
        let mut delta = 0isize;
        for op in &tx.ops {
            let cur_text = self.buffer.slice_bytes(op.range.clone())?;
            let post_start = (op.range.start as isize + delta) as usize;
            let post_end = post_start + op.text.len();
            undo_ops.push(EditOp {
                range: post_start..post_end,
                text: cur_text,
            });
            delta += op.text.len() as isize - (op.range.end - op.range.start) as isize;
        }

        for op in tx.ops.iter().rev() {
            self.buffer.replace(op.range.clone(), &op.text)?;
        }

        self.cursors = tx.before_cursors.clone();
        self.revision += 1;
        self.undo_stack.push(Transaction {
            ops: undo_ops,
            before_cursors: tx.after_cursors,
            after_cursors: tx.before_cursors,
        });
        Ok(self.revision)
    }
}

fn validate_post_offset(
    buf: &TextBuffer,
    sorted_ops: &[EditOp],
    new_len: usize,
    offset: usize,
) -> Result<(), EditorError> {
    if offset > new_len {
        return Err(EditorError::OutOfBounds {
            offset,
            len: new_len,
        });
    }
    let mut old_pos = 0usize;
    let mut new_pos = 0usize;
    for op in sorted_ops {
        let gap = op.range.start - old_pos;
        if offset <= new_pos + gap {
            let old_offset = old_pos + (offset - new_pos);
            return buf.validate_char_boundary(old_offset);
        }
        new_pos += gap;
        let ins_len = op.text.len();
        if offset < new_pos + ins_len {
            let local = offset - new_pos;
            if !op.text.is_char_boundary(local) {
                return Err(EditorError::InvalidUtf8Boundary(offset));
            }
            return Ok(());
        }
        new_pos += ins_len;
        old_pos = op.range.end;
    }
    let old_offset = old_pos + (offset - new_pos);
    buf.validate_char_boundary(old_offset)
}

fn remap_offset(offset: usize, sorted_ops: &[EditOp]) -> usize {
    let mut delta = 0isize;
    for op in sorted_ops {
        if offset < op.range.start {
            break;
        }
        if offset <= op.range.end {
            return (op.range.start as isize + delta) as usize + op.text.len();
        }
        delta += op.text.len() as isize - (op.range.end - op.range.start) as isize;
    }
    (offset as isize + delta) as usize
}
