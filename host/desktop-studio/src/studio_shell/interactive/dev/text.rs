use super::{DevEdit, DevWorkspaceState};

impl DevWorkspaceState {
    pub(super) fn clamp_cursor(&mut self) {
        if self.edit_lines.is_empty() {
            self.cursor_line = 0;
            self.cursor_col = 0;
            return;
        }
        self.cursor_line = self.cursor_line.min(self.edit_lines.len() - 1);
        self.cursor_col = clamp_char_boundary(&self.edit_lines[self.cursor_line], self.cursor_col);
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.show_output {
            self.scroll_output(delta);
            return;
        }
        if self.edit_lines.is_empty() {
            self.cursor_line = 0;
            self.cursor_col = 0;
            return;
        }
        let max_idx = self.edit_lines.len() as isize - 1;
        self.cursor_line = (self.cursor_line as isize + delta).clamp(0, max_idx) as usize;
        self.clamp_cursor();
        self.refresh_preview();
    }

    pub fn page_cursor(&mut self, pages: isize) {
        self.move_cursor(pages * 10);
    }

    pub fn move_col(&mut self, delta: isize) {
        self.clamp_cursor();
        let Some(line) = self.edit_lines.get(self.cursor_line) else {
            return;
        };
        if delta < 0 {
            let steps = (-delta) as usize;
            let mut col = self.cursor_col;
            for _ in 0..steps {
                if col == 0 {
                    break;
                }
                col -= 1;
                while col > 0 && !line.is_char_boundary(col) {
                    col -= 1;
                }
            }
            self.cursor_col = col;
        } else if delta > 0 {
            let steps = delta as usize;
            let mut col = self.cursor_col;
            let len = line.len();
            for _ in 0..steps {
                if col >= len {
                    break;
                }
                col += 1;
                while col < len && !line.is_char_boundary(col) {
                    col += 1;
                }
            }
            self.cursor_col = col;
        }
    }

    pub fn cursor_home(&mut self) {
        self.cursor_col = 0;
    }

    pub fn cursor_end(&mut self) {
        self.clamp_cursor();
        if let Some(line) = self.edit_lines.get(self.cursor_line) {
            self.cursor_col = line.len();
        }
    }

    fn push_edit_undo(&mut self) {
        const MAX_UNDO: usize = 64;
        self.code.source_revision = Default::default();
        self.last_match_line = None;
        if self.edit_undo_stack.len() >= MAX_UNDO {
            self.edit_undo_stack.remove(0);
        }
        self.edit_undo_stack.push(DevEdit {
            lines: self.edit_lines.clone(),
            endings: self.endings.clone(),
            line: self.cursor_line,
            col: self.cursor_col,
        });
        self.edit_redo_stack.clear();
    }

    pub fn undo_edit(&mut self) -> bool {
        let Some(edit) = self.edit_undo_stack.pop() else {
            return false;
        };
        let previous = self.replace_edit(edit);
        self.edit_redo_stack.push(previous);
        self.finish_history_edit();
        true
    }

    pub fn redo_edit(&mut self) -> bool {
        let Some(edit) = self.edit_redo_stack.pop() else {
            return false;
        };
        let previous = self.replace_edit(edit);
        self.edit_undo_stack.push(previous);
        self.finish_history_edit();
        true
    }

    fn finish_history_edit(&mut self) {
        self.code.source_revision = Default::default();
        self.last_match_line = None;
        self.clamp_cursor();
        // Undoing a conflicted draft back to its original text must let the
        // user switch away and reopen the version now on disk.
        self.dirty = self
            .loaded
            .as_ref()
            .is_some_and(|(_, original)| self.edit_text().as_ref() != Some(original));
        if !self.dirty {
            self.save_error = None;
        }
        self.show_output = false;
        self.refresh_preview();
    }

    pub fn insert_char(&mut self, ch: char) {
        if !self.can_edit() || !ch.is_ascii() || ch.is_ascii_control() {
            return;
        }
        if self.edit_lines.is_empty() {
            self.edit_lines.push(String::new());
            self.cursor_line = 0;
            self.cursor_col = 0;
        }
        self.clamp_cursor();
        self.push_edit_undo();
        let line = &mut self.edit_lines[self.cursor_line];
        line.insert(self.cursor_col, ch);
        self.cursor_col += ch.len_utf8();
        self.dirty = true;
        self.refresh_preview();
    }

    pub fn backspace(&mut self) {
        if !self.can_edit() || self.edit_lines.is_empty() {
            return;
        }
        self.clamp_cursor();
        if self.cursor_col == 0 && self.cursor_line == 0 {
            return;
        }
        self.push_edit_undo();
        if self.cursor_col > 0 {
            let line = &mut self.edit_lines[self.cursor_line];
            let mut prev = self.cursor_col - 1;
            while prev > 0 && !line.is_char_boundary(prev) {
                prev -= 1;
            }
            line.remove(prev);
            self.cursor_col = prev;
            self.dirty = true;
        } else if self.cursor_line > 0 {
            let tail = self.edit_lines.remove(self.cursor_line);
            self.cursor_line -= 1;
            self.endings.remove(self.cursor_line);
            let join_col = self.edit_lines[self.cursor_line].len();
            self.edit_lines[self.cursor_line].push_str(&tail);
            self.cursor_col = join_col;
            self.dirty = true;
        }
        self.refresh_preview();
    }

    pub fn insert_newline(&mut self) {
        if !self.can_edit() || self.edit_lines.is_empty() {
            return;
        }
        self.clamp_cursor();
        self.push_edit_undo();
        let tail = self.edit_lines[self.cursor_line].split_off(self.cursor_col);
        let ending = self
            .endings
            .get(self.cursor_line)
            .or(self.endings.last())
            .copied()
            .unwrap_or("\n");
        self.endings.insert(self.cursor_line, ending);
        self.cursor_line += 1;
        self.cursor_col = 0;
        self.edit_lines.insert(self.cursor_line, tail);
        self.dirty = true;
        self.refresh_preview();
    }

    pub fn find_next(&mut self, query: &str) -> Option<usize> {
        let q = query.trim();
        if q.is_empty() || self.edit_lines.is_empty() {
            return None;
        }
        let q_lower = q.to_ascii_lowercase();
        let changed = self.search_query != q;
        self.search_query = q.to_string();
        self.clamp_cursor();
        let n = self.edit_lines.len();
        let start = if changed {
            self.cursor_line
        } else {
            (self.cursor_line + 1) % n
        };
        for offset in 0..n {
            let li = (start + offset) % n;
            let lower = self.edit_lines[li].to_ascii_lowercase();
            if let Some(pos) = lower.find(&q_lower) {
                self.cursor_line = li;
                self.cursor_col = clamp_char_boundary(&self.edit_lines[li], pos);
                self.last_match_line = Some(li);
                self.show_output = false;
                self.refresh_preview();
                return Some(li);
            }
        }
        self.last_match_line = None;
        None
    }

    /// Moves the cursor cyclically to the next Rust item (`fn`/`struct`/`enum`/`trait`/`impl`) definition.
    pub fn jump_next_symbol(&mut self) -> Option<(usize, String)> {
        if self.edit_lines.is_empty() {
            return None;
        }
        self.clamp_cursor();
        let n = self.edit_lines.len();
        for offset in 0..n {
            let li = (self.cursor_line + 1 + offset) % n;
            let trimmed = self.edit_lines[li].trim_start();
            if let Some(sym) = extract_rust_symbol(trimmed) {
                self.cursor_line = li;
                self.cursor_col = 0;
                self.show_output = false;
                self.refresh_preview();
                return Some((li, sym));
            }
        }
        None
    }

    pub(crate) fn edit_text(&self) -> Option<String> {
        if self.edit_lines.len() != self.endings.len() + 1 {
            return None;
        }
        let mut body = String::new();
        for (line, ending) in self.edit_lines.iter().zip(&self.endings) {
            body.push_str(line);
            body.push_str(ending);
        }
        body.push_str(self.edit_lines.last()?);
        Some(body)
    }
}

fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut c = idx.min(s.len());
    while c > 0 && !s.is_char_boundary(c) {
        c -= 1;
    }
    c
}

fn extract_rust_symbol(trimmed: &str) -> Option<String> {
    const PREFIXES: [&str; 16] = [
        "pub async fn ",
        "pub const fn ",
        "pub unsafe fn ",
        "pub fn ",
        "async fn ",
        "const fn ",
        "unsafe fn ",
        "fn ",
        "pub struct ",
        "struct ",
        "pub enum ",
        "enum ",
        "pub trait ",
        "trait ",
        "impl ",
        "impl<",
    ];
    for prefix in PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let tail = if prefix == "impl<" {
                rest.find('>').map_or(rest, |idx| &rest[idx + 1..]).trim_start()
            } else {
                rest.trim_start()
            };
            let ident: String = tail
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                .collect();
            if !ident.is_empty() {
                return Some(ident);
            }
            return Some(prefix.trim().to_string());
        }
    }
    None
}
