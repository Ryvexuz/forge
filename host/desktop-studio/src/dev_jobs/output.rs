//! A bounded tail in the same stdout-then-stderr order as Cargo's old log.
use super::process::Stream;
use crate::{
    project_docs::dev_workspace::{
        MAX_LINE_BYTES, MAX_OUTPUT_LINES, MAX_PAYLOAD_BYTES, remaining_log_bytes,
    },
    studio_shell::DevWorkspaceState,
};
use foundation::json::write_escaped_str;
use std::collections::VecDeque;

// Keep the existing command-history limit, including any omission notice.
const HISTORY: usize = 4096;

#[derive(Default)]
struct Pipe {
    line: Vec<u8>,
    truncated: bool,
    rows: VecDeque<String>,
}

impl Pipe {
    fn terminate(&mut self, newline: bool) -> usize {
        const NOTICE: &str = " [output line truncated]";
        if newline && !self.truncated && self.line.last() == Some(&b'\r') {
            self.line.pop();
        }
        // Limit the converted length too. One invalid byte may expand to a
        // three-byte replacement character, and a read can split a scalar.
        let mut row = String::from_utf8_lossy(&self.line).into_owned();
        if self.truncated || row.len() > MAX_LINE_BYTES {
            let mut end = MAX_LINE_BYTES - NOTICE.len();
            while !row.is_char_boundary(end) {
                end -= 1;
            }
            row.truncate(end);
            row.push_str(NOTICE);
            row.shrink_to_fit();
        }
        self.line.clear();
        self.truncated = false;
        let bytes = row.len();
        self.rows.push_back(row);
        bytes
    }
}

pub(crate) struct Log {
    stdout: Pipe,
    stderr: Pipe,
    history: usize,
    bytes: usize,
    omitted: u64,
}

impl Log {
    pub(super) fn cargo() -> Self {
        Self {
            history: HISTORY,
            ..Self::workspace()
        }
    }

    pub(super) fn workspace() -> Self {
        Self {
            stdout: Pipe::default(),
            stderr: Pipe::default(),
            history: MAX_OUTPUT_LINES,
            bytes: 0,
            omitted: 0,
        }
    }

    pub(crate) fn append_diagnostic(&mut self, message: &str) {
        if !self.stderr.line.is_empty() {
            self.bytes += self.stderr.terminate(false);
        }
        self.push(Stream::Stderr, message.as_bytes());
        self.push(Stream::Stderr, b"\n");
    }

    pub(super) fn push(&mut self, stream: Stream, bytes: &[u8]) {
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            let pipe = match stream {
                Stream::Stdout => &mut self.stdout,
                Stream::Stderr => &mut self.stderr,
            };
            let line = part.strip_suffix(b"\n");
            let chunk = line.unwrap_or(part);
            // One extra byte distinguishes a full legal row followed by CRLF.
            let n = chunk.len().min(MAX_LINE_BYTES + 1 - pipe.line.len());
            pipe.line.extend_from_slice(&chunk[..n]);
            pipe.truncated |= n < chunk.len();
            if line.is_some() {
                self.bytes += pipe.terminate(true);
                self.trim();
            }
        }
    }

    fn count(&self) -> usize {
        self.stdout.rows.len() + self.stderr.rows.len()
    }

    fn omit(&mut self) {
        let first = self
            .stdout
            .rows
            .pop_front()
            .or_else(|| self.stderr.rows.pop_front());
        self.bytes -= first.expect("nonempty command log").len();
        self.omitted = self.omitted.saturating_add(1);
    }

    fn trim(&mut self) {
        while self.count() > self.history || self.bytes > MAX_PAYLOAD_BYTES {
            self.omit();
        }
    }

    pub(crate) fn finish(mut self) -> Vec<String> {
        for pipe in [&mut self.stdout, &mut self.stderr] {
            if !pipe.line.is_empty() {
                self.bytes += pipe.terminate(false);
            }
        }
        self.trim();
        let mut rows = Vec::new();
        if self.omitted > 0 {
            loop {
                let notice = format!("[{} earlier output lines omitted]", self.omitted);
                if self.count() < self.history && self.bytes + notice.len() <= MAX_PAYLOAD_BYTES {
                    rows.push(notice);
                    break;
                }
                self.omit();
            }
        }
        rows.extend(self.stdout.rows);
        rows.extend(self.stderr.rows);
        rows
    }
}

/// Git output used to be decoded strictly. Validate even bytes a bounded
/// display log omits, carrying at most one incomplete UTF-8 scalar between reads.
#[derive(Default)]
pub(super) struct Utf8 {
    tail: Vec<u8>,
    error: Option<std::str::Utf8Error>,
}

impl Utf8 {
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        if self.error.is_some() {
            return;
        }
        self.tail.extend_from_slice(bytes);
        match std::str::from_utf8(&self.tail) {
            Ok(_) => self.tail.clear(),
            Err(e) if e.error_len().is_none() => {
                self.tail.drain(..e.valid_up_to());
            }
            Err(e) => self.error = Some(e),
        }
    }

    pub(super) fn finish(self) -> Result<(), String> {
        if let Some(e) = self.error {
            return Err(e.to_string());
        }
        std::str::from_utf8(&self.tail)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// A line can grow after JSON escaping. Keep the newest diagnostics within
/// the space actually left by this editor, accounting for quotes and commas.
fn fit(mut lines: Vec<String>, room: usize) -> Result<Vec<String>, String> {
    const NOTICE: &str = "[earlier output lines omitted to fit the Dev workspace]";
    let mut scratch = String::new();
    let mut used = 0;
    let mut first = lines.len();
    for line in lines.iter().rev() {
        scratch.clear();
        write_escaped_str(line, &mut scratch);
        let count = lines.len() - first;
        let scroll_extra = (count + 1).saturating_sub(8).checked_ilog10().unwrap_or(0) as usize;
        let added = scratch.len() + usize::from(count != 0);
        if used + added + scroll_extra > room {
            break;
        }
        used += added;
        first -= 1;
    }
    if first > 0 {
        loop {
            let count = lines.len() - first;
            let scroll_extra = (count + 1).saturating_sub(8).checked_ilog10().unwrap_or(0) as usize;
            if used + NOTICE.len() + 2 + usize::from(count != 0) + scroll_extra <= room {
                lines.drain(..first);
                lines.insert(0, NOTICE.to_owned());
                break;
            }
            let line = lines
                .get(first)
                .ok_or("no room for the command log in this Dev workspace")?;
            scratch.clear();
            write_escaped_str(line, &mut scratch);
            used -= scratch.len() + usize::from(count > 1);
            first += 1;
        }
    }
    Ok(lines)
}

pub(crate) fn publish(
    dev: &mut DevWorkspaceState,
    command: String,
    code: Option<i32>,
    rows: Vec<String>,
) -> Result<(), String> {
    let previous = std::mem::replace(&mut dev.last_command, command);
    let exit = std::mem::replace(&mut dev.last_exit_code, code);
    let output = std::mem::take(&mut dev.last_output_lines);
    let scroll = std::mem::take(&mut dev.output_scroll);
    match remaining_log_bytes(dev).and_then(|room| fit(rows, room)) {
        Ok(lines) => {
            dev.last_output_lines = lines;
            dev.output_scroll = dev.last_output_lines.len().saturating_sub(8);
            Ok(())
        }
        Err(reason) => {
            dev.last_command = previous;
            dev.last_exit_code = exit;
            dev.last_output_lines = output;
            dev.output_scroll = scroll;
            Err(format!("command log omitted: {reason}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_split_crlf_and_scalars_at_the_line_boundary() {
        let mut log = Log::cargo();
        log.push(Stream::Stderr, b"last\r");
        log.push(Stream::Stdout, &vec![b'a'; MAX_LINE_BYTES - 2]);
        log.push(Stream::Stdout, &[0xc3]);
        log.push(Stream::Stdout, &[0xa9, b'\r']);
        log.push(Stream::Stdout, b"\n\nno newline");
        let rows = log.finish();
        assert_eq!(rows[0], "a".repeat(MAX_LINE_BYTES - 2) + "é");
        assert_eq!(&rows[1..], ["", "no newline", "last\r"]);
    }

    #[test]
    fn noisy_stdout_never_evicts_retained_stderr() {
        let mut log = Log::cargo();
        log.push(Stream::Stderr, b"last error\n");
        for _ in 0..HISTORY {
            log.push(Stream::Stdout, b"row\n");
        }
        let rows = log.finish();
        assert_eq!(rows.len(), HISTORY);
        assert_eq!(rows[0], "[2 earlier output lines omitted]");
        assert_eq!(rows.last().unwrap(), "last error");
    }

    #[test]
    fn validates_omitted_utf8_across_pipe_reads() {
        let mut valid = Utf8::default();
        valid.feed(&[0xc3]);
        valid.feed(&[0xa9, b'x']);
        valid.finish().unwrap();
        for bytes in [vec![0xff, b'x'], vec![b'x', 0xc3]] {
            let mut invalid = Utf8::default();
            invalid.feed(&bytes);
            assert!(invalid.finish().is_err());
        }
    }
}
