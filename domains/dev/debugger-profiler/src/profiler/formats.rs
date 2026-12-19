//! Profile importers (`perf script`), exporters (Speedscope JSON, Chrome Trace JSON),
//! and per-symbol call-tree queries for [`StackProfiler`].

use std::collections::{BTreeMap, BTreeSet};

use foundation::json::write_escaped_str;

use super::StackProfiler;

/// Maximum accepted `perf script` text size (64 MiB).
const MAX_PERF_SCRIPT_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of frames permitted in a single `perf script` sample stack.
const MAX_PERF_STACK_DEPTH: usize = 1024;

/// Summary statistics returned by [`StackProfiler::from_perf_script`] and
/// [`StackProfiler::from_perf_script_filtered`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PerfImportStats {
    pub samples: usize,
    pub skipped_empty: usize,
    pub max_depth: usize,
}

/// Immediate callers, immediate callees, self time, and deduplicated inclusive time
/// for a single symbol across all recorded stacks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallTreeView {
    pub callers: BTreeMap<String, u64>,
    pub callees: BTreeMap<String, u64>,
    pub self_us: u64,
    pub total_us: u64,
}

struct PerfHeader<'a> {
    comm: &'a str,
}

impl StackProfiler {
    /// Parses `perf script` text into a [`StackProfiler`], weighting each imported
    /// non-empty sample by `weight_per_sample_us` microseconds.
    pub fn from_perf_script(
        text: &str,
        weight_per_sample_us: u64,
    ) -> Result<(Self, PerfImportStats), String> {
        Self::from_perf_script_filtered(text, weight_per_sample_us, None)
    }

    /// Parses `perf script` text into a [`StackProfiler`], optionally keeping only
    /// records whose `comm` field exactly matches `comm_filter`.
    ///
    /// Sample weights are always `weight_per_sample_us` microseconds; if a header
    /// includes an event period token, it is validated as an unsigned 64-bit integer.
    pub fn from_perf_script_filtered(
        text: &str,
        weight_per_sample_us: u64,
        comm_filter: Option<&str>,
    ) -> Result<(Self, PerfImportStats), String> {
        if text.len() > MAX_PERF_SCRIPT_BYTES {
            return Err(format!(
                "perf script input exceeds max size of {MAX_PERF_SCRIPT_BYTES} bytes (got {} bytes)",
                text.len()
            ));
        }
        if weight_per_sample_us == 0 {
            return Err("weight_per_sample_us must be greater than zero".to_string());
        }

        let mut profiler = Self::new();
        let mut stats = PerfImportStats::default();

        let mut in_record = false;
        let mut include_current = false;
        let mut current_header_line = 0_usize;
        let mut current_frames: Vec<String> = Vec::new();
        let mut current_depth = 0_usize;

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw_line.trim_end_matches('\r');

            if line.trim().is_empty() {
                if in_record {
                    flush_perf_record(
                        &mut profiler,
                        &mut stats,
                        include_current,
                        current_header_line,
                        &mut current_frames,
                        weight_per_sample_us,
                    )?;
                    in_record = false;
                    include_current = false;
                    current_depth = 0;
                }
                continue;
            }

            if !in_record {
                if line.starts_with('#') {
                    continue;
                }
                if line.starts_with(|c: char| c.is_ascii_whitespace()) {
                    return Err(format!(
                        "line {line_no}: unexpected indented frame line before sample header"
                    ));
                }
                let header = parse_perf_header(line, line_no)?;
                in_record = true;
                current_header_line = line_no;
                include_current = comm_filter.is_none_or(|target| header.comm == target);
                current_frames.clear();
                current_depth = 0;
                continue;
            }

            if !line.starts_with(|c: char| c.is_ascii_whitespace()) {
                return Err(format!(
                    "line {line_no}: expected indented frame line or blank line separating records, got {:?}",
                    line.trim()
                ));
            }
            if current_depth >= MAX_PERF_STACK_DEPTH {
                return Err(format!(
                    "line {line_no}: stack depth exceeds maximum of {MAX_PERF_STACK_DEPTH} frames"
                ));
            }
            let sym = parse_perf_frame(line, line_no)?;
            current_depth += 1;
            if include_current {
                current_frames.push(sym);
            }
        }

        if in_record {
            flush_perf_record(
                &mut profiler,
                &mut stats,
                include_current,
                current_header_line,
                &mut current_frames,
                weight_per_sample_us,
            )?;
        }

        Ok((profiler, stats))
    }

    /// Exports this profile in Speedscope's `"sampled"` JSON format with a deduplicated
    /// `shared.frames` table and microsecond weights.
    pub fn to_speedscope_json(&self, name: &str) -> String {
        let mut frame_ids: BTreeMap<&str, usize> = BTreeMap::new();
        let mut frames: Vec<&str> = Vec::new();
        let mut samples: Vec<Vec<usize>> = Vec::with_capacity(self.folded.len());
        let mut weights: Vec<u64> = Vec::with_capacity(self.folded.len());
        let mut end_value = 0_u128;

        for (stack, &weight) in &self.folded {
            let mut sample_frames = Vec::new();
            for sym in stack.split(';') {
                let id = match frame_ids.get(sym) {
                    Some(&existing) => existing,
                    None => {
                        let next = frames.len();
                        frames.push(sym);
                        frame_ids.insert(sym, next);
                        next
                    }
                };
                sample_frames.push(id);
            }
            samples.push(sample_frames);
            weights.push(weight);
            end_value = end_value.saturating_add(u128::from(weight));
        }

        let mut out = String::new();
        out.push_str(r#"{"$schema":"https://www.speedscope.app/file-format-schema.json","version":"0.0.1","activeProfileIndex":0,"exporter":"forge-debugger-profiler","shared":{"frames":["#);
        for (i, frame) in frames.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(r#"{"name":"#);
            write_escaped_str(frame, &mut out);
            out.push('}');
        }
        out.push_str(r#"]},"profiles":[{"type":"sampled","name":"#);
        write_escaped_str(name, &mut out);
        out.push_str(r#","unit":"microseconds","startValue":0,"endValue":"#);
        out.push_str(&end_value.to_string());
        out.push_str(r#","samples":["#);
        for (i, sample) in samples.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('[');
            for (j, frame_id) in sample.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push_str(&frame_id.to_string());
            }
            out.push(']');
        }
        out.push_str(r#"],"weights":["#);
        for (i, weight) in weights.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&weight.to_string());
        }
        out.push_str("]}]}");
        out
    }

    /// Exports this profile as a Chrome Trace JSON object (`{"traceEvents":[...]}`)
    /// where each folded stack becomes sequentially laid-out nested `"ph": "X"` events.
    pub fn to_chrome_trace_json(&self) -> String {
        let mut out = String::from(r#"{"traceEvents":["#);
        let mut cursor = 0_u128;
        let mut first = true;

        for (stack, &weight) in &self.folded {
            for sym in stack.split(';') {
                if !first {
                    out.push(',');
                }
                first = false;
                out.push_str(r#"{"name":"#);
                write_escaped_str(sym, &mut out);
                out.push_str(r#","cat":"cpu","ph":"X","ts":"#);
                out.push_str(&cursor.to_string());
                out.push_str(r#","dur":"#);
                out.push_str(&weight.to_string());
                out.push_str(r#","pid":1,"tid":1}"#);
            }
            cursor = cursor.saturating_add(u128::from(weight));
        }

        out.push_str("]}");
        out
    }

    /// Computes immediate callers, immediate callees, self time, and inclusive time
    /// for `symbol`. Recursive occurrences within a single stack are counted at most once
    /// for `total_us`, `callers`, and `callees`.
    pub fn call_tree_view(&self, symbol: &str) -> CallTreeView {
        let mut view = CallTreeView::default();

        for (stack, &weight) in &self.folded {
            let parts: Vec<&str> = stack.split(';').collect();
            let mut matched = false;
            let mut seen_callers: BTreeSet<&str> = BTreeSet::new();
            let mut seen_callees: BTreeSet<&str> = BTreeSet::new();

            for (idx, &sym) in parts.iter().enumerate() {
                if sym != symbol {
                    continue;
                }
                matched = true;
                if idx > 0 {
                    let caller = parts[idx - 1];
                    if seen_callers.insert(caller) {
                        let entry = view.callers.entry(caller.to_string()).or_insert(0);
                        *entry = entry.saturating_add(weight);
                    }
                }
                if idx + 1 < parts.len() {
                    let callee = parts[idx + 1];
                    if seen_callees.insert(callee) {
                        let entry = view.callees.entry(callee.to_string()).or_insert(0);
                        *entry = entry.saturating_add(weight);
                    }
                } else {
                    view.self_us = view.self_us.saturating_add(weight);
                }
            }

            if matched {
                view.total_us = view.total_us.saturating_add(weight);
            }
        }

        view
    }
}

fn flush_perf_record(
    profiler: &mut StackProfiler,
    stats: &mut PerfImportStats,
    include_current: bool,
    header_line: usize,
    frames: &mut Vec<String>,
    weight_per_sample_us: u64,
) -> Result<(), String> {
    if !include_current {
        frames.clear();
        return Ok(());
    }
    if frames.is_empty() {
        stats.skipped_empty += 1;
        return Ok(());
    }

    frames.reverse();
    let depth = frames.len();
    let key = frames.join(";");
    frames.clear();

    let new_entry = profiler
        .folded
        .get(&key)
        .copied()
        .unwrap_or(0)
        .checked_add(weight_per_sample_us)
        .ok_or_else(|| format!("line {header_line}: weight overflow for stack {key:?}"))?;
    let new_total = profiler
        .total_us
        .checked_add(weight_per_sample_us)
        .ok_or_else(|| format!("line {header_line}: total_us overflow"))?;

    profiler.folded.insert(key, new_entry);
    profiler.total_us = new_total;
    stats.samples += 1;
    stats.max_depth = stats.max_depth.max(depth);
    Ok(())
}

fn parse_perf_header(line: &str, line_no: usize) -> Result<PerfHeader<'_>, String> {
    let trimmed = line.trim_end();
    let tokens = split_ascii_ws_spans(trimmed);
    if tokens.len() < 4 {
        return Err(format!(
            "line {line_no}: malformed perf script header {trimmed:?}"
        ));
    }

    let event = tokens[tokens.len() - 1].2;
    let Some(event_name) = event.strip_suffix(':') else {
        return Err(format!(
            "line {line_no}: malformed perf script header event {event:?} (expected trailing ':')"
        ));
    };
    if event_name.is_empty() {
        return Err(format!(
            "line {line_no}: malformed perf script header: empty event name"
        ));
    }

    let prev_idx = tokens.len() - 2;
    let prev = tokens[prev_idx].2;
    let time_idx = if is_timestamp_token(prev) {
        prev_idx
    } else if prev_idx >= 1 && is_timestamp_token(tokens[prev_idx - 1].2) {
        if !prev.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!(
                "line {line_no}: invalid period {prev:?} in perf script header"
            ));
        }
        prev.parse::<u64>().map_err(|_| {
            format!("line {line_no}: period {prev:?} overflows u64 in perf script header")
        })?;
        prev_idx - 1
    } else {
        return Err(format!(
            "line {line_no}: malformed perf script header timestamp in {trimmed:?}"
        ));
    };

    let mut idx = time_idx;
    if idx == 0 {
        return Err(format!(
            "line {line_no}: malformed perf script header (missing pid/tid) in {trimmed:?}"
        ));
    }
    if is_cpu_token(tokens[idx - 1].2) {
        idx -= 1;
    }
    if idx == 0 {
        return Err(format!(
            "line {line_no}: malformed perf script header (missing pid/tid) in {trimmed:?}"
        ));
    }
    let pid_idx = idx - 1;
    if !is_pid_tid_token(tokens[pid_idx].2) {
        return Err(format!(
            "line {line_no}: malformed perf script header pid/tid {:?}",
            tokens[pid_idx].2
        ));
    }
    if pid_idx == 0 {
        return Err(format!(
            "line {line_no}: malformed perf script header (missing comm) in {trimmed:?}"
        ));
    }

    let comm = trimmed[..tokens[pid_idx].0].trim();
    if comm.is_empty() {
        return Err(format!(
            "line {line_no}: malformed perf script header (empty comm) in {trimmed:?}"
        ));
    }

    Ok(PerfHeader { comm })
}

fn parse_perf_frame(line: &str, line_no: usize) -> Result<String, String> {
    let trimmed = line.trim();
    let Some((addr, rest)) = split_first_ascii_ws(trimmed) else {
        return Err(format!(
            "line {line_no}: malformed stack frame {trimmed:?} (missing symbol)"
        ));
    };
    if !is_hex_address(addr) {
        return Err(format!(
            "line {line_no}: malformed stack frame address {addr:?}"
        ));
    }

    let rest = rest.trim();
    if rest.is_empty() {
        return Err(format!(
            "line {line_no}: malformed stack frame {trimmed:?} (missing symbol)"
        ));
    }

    let without_dso = strip_trailing_dso(rest).trim_end();
    let without_offset = strip_hex_offset(without_dso).trim();
    if without_offset.is_empty() {
        return Err(format!(
            "line {line_no}: malformed stack frame {trimmed:?} (empty symbol)"
        ));
    }

    Ok(without_offset.replace(';', ":"))
}

fn split_ascii_ws_spans(s: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if start < i {
            out.push((start, i, &s[start..i]));
        }
    }
    out
}

fn split_first_ascii_ws(s: &str) -> Option<(&str, &str)> {
    let idx = s.find(|c: char| c.is_ascii_whitespace())?;
    Some((&s[..idx], &s[idx..]))
}

fn is_timestamp_token(tok: &str) -> bool {
    let Some(body) = tok.strip_suffix(':') else {
        return false;
    };
    if body.is_empty() {
        return false;
    }
    if let Some((secs, frac)) = body.split_once('.') {
        !secs.is_empty()
            && !frac.is_empty()
            && secs.bytes().all(|b| b.is_ascii_digit())
            && frac.bytes().all(|b| b.is_ascii_digit())
    } else {
        body.bytes().all(|b| b.is_ascii_digit())
    }
}

fn is_cpu_token(tok: &str) -> bool {
    tok.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn is_pid_tid_token(tok: &str) -> bool {
    if let Some((pid, tid)) = tok.split_once('/') {
        !pid.is_empty()
            && !tid.is_empty()
            && pid.bytes().all(|b| b.is_ascii_digit())
            && tid.bytes().all(|b| b.is_ascii_digit())
    } else {
        !tok.is_empty() && tok.bytes().all(|b| b.is_ascii_digit())
    }
}

fn is_hex_address(tok: &str) -> bool {
    let hex = tok
        .strip_prefix("0x")
        .or_else(|| tok.strip_prefix("0X"))
        .unwrap_or(tok);
    !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn strip_trailing_dso(s: &str) -> &str {
    if !s.ends_with(')') {
        return s;
    }
    let mut depth = 0_usize;
    let mut open_idx = None;
    for (idx, ch) in s.char_indices().rev() {
        match ch {
            ')' => depth += 1,
            '(' => {
                depth -= 1;
                if depth == 0 {
                    open_idx = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(start) = open_idx else {
        return s;
    };
    if start > 0 && s.as_bytes()[start - 1].is_ascii_whitespace() {
        &s[..start]
    } else {
        s
    }
}

fn strip_hex_offset(sym: &str) -> &str {
    if let Some((base, off)) = sym.rsplit_once('+')
        && !base.is_empty()
        && let Some(hex) = off.strip_prefix("0x").or_else(|| off.strip_prefix("0X"))
        && !hex.is_empty()
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return base;
    }
    sym
}
