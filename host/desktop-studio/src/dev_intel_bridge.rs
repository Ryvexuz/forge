//! Unified Dev Studio semantic code-intelligence and profiler snapshot bridge.
//!
//! Combines `semantic_index` (multi-file symbol/reference indexing) with
//! `debugger_profiler` (`StackProfiler` + `LogHistogram` frame/span aggregation
//! and budget-overrun detection), and publishes deterministic canonical JSON and
//! compact human-readable text reports into `asset_db::AssetDb`.

use crate::json_escape;
use asset_db::{AssetDb, AssetKind};
use debugger_profiler::StackProfiler;
use debugger_profiler::log_histogram::LogHistogram;
use semantic_index::{Lang, SemanticIndex, SymbolKind};
use std::collections::{BTreeMap, BTreeSet};

/// Schema identifier embedded in published `dev_intel_bridge` artifacts.
pub const SCHEMA_VERSION: &str = "dev_intel.v1";

/// Maximum accepted project name length in bytes.
pub const MAX_PROJECT_NAME_LEN: usize = 64;

/// Maximum accepted relative source path length in bytes.
pub const MAX_REL_PATH_LEN: usize = 512;

/// Maximum number of source files accepted per snapshot request.
pub const MAX_FILES: usize = 256;

/// Maximum size in bytes of a single source file.
pub const MAX_FILE_BYTES: usize = 1024 * 1024;

/// Maximum combined size in bytes of all source files in one request.
pub const MAX_TOTAL_SOURCE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of symbol queries accepted per request.
pub const MAX_SYMBOL_QUERIES: usize = 128;

/// Maximum length in bytes of a symbol query string.
pub const MAX_SYMBOL_QUERY_LEN: usize = 256;

/// Maximum number of span timing samples accepted per request.
pub const MAX_SPAN_SAMPLES: usize = 16_384;

/// Maximum call-stack depth accepted on a single span sample.
pub const MAX_STACK_DEPTH: usize = 64;

/// Maximum length in bytes of a single frame name inside a span stack.
pub const MAX_FRAME_NAME_LEN: usize = 256;

/// Maximum accepted frame budget in milliseconds (60 seconds).
pub const MAX_FRAME_BUDGET_MS: f64 = 60_000.0;

/// Maximum accepted duration in milliseconds for a single span sample (1 hour).
pub const MAX_SPAN_DURATION_MS: f64 = 3_600_000.0;

/// Log-linear histogram precision (`2^-8` < 0.4% relative bucket width).
const HIST_SUB_BUCKET_BITS: u8 = 8;

/// One timing sample feeding `debugger_profiler`.
#[derive(Debug, Clone, PartialEq)]
pub struct SpanSampleInput {
    /// Call stack ordered bottom-up (root frame first, leaf span last).
    pub stack: Vec<String>,
    /// Observed duration in milliseconds (finite, non-negative, bounded).
    pub duration_ms: f64,
    /// Logical frame index used to aggregate per-frame totals against `frame_budget_ms`.
    pub frame_index: u64,
}

/// Request payload for [`run_dev_intel_snapshot`].
#[derive(Debug, Clone, PartialEq)]
pub struct DevIntelRequest {
    /// Safe project identifier (`[A-Za-z0-9._-]`, non-empty, no traversal).
    pub project_name: String,
    /// In-memory source files as `(relative_path, source_text)` pairs.
    pub files: Vec<(String, String)>,
    /// Symbol names to resolve in the semantic index.
    pub symbol_queries: Vec<String>,
    /// Per-frame time budget in milliseconds (finite, strictly positive).
    pub frame_budget_ms: f64,
    /// Span timing samples to aggregate via `debugger_profiler`.
    pub span_samples: Vec<SpanSampleInput>,
}

impl DevIntelRequest {
    /// Validates all fields fail-closed before indexing, profiling, or publishing.
    pub fn validate(&self) -> Result<(), String> {
        validate_project_name(&self.project_name)?;

        if !self.frame_budget_ms.is_finite()
            || self.frame_budget_ms <= 0.0
            || self.frame_budget_ms > MAX_FRAME_BUDGET_MS
        {
            return Err(format!(
                "invalid frame_budget_ms {}: must be finite and in (0, {MAX_FRAME_BUDGET_MS}]",
                self.frame_budget_ms
            ));
        }

        if self.files.len() > MAX_FILES {
            return Err(format!(
                "too many files ({}): maximum is {MAX_FILES}",
                self.files.len()
            ));
        }

        let mut seen_paths = BTreeSet::new();
        let mut total_bytes = 0usize;
        for (path, content) in &self.files {
            validate_safe_rel_path(path)?;
            if !seen_paths.insert(path.as_str()) {
                return Err(format!("duplicate source file path '{path}'"));
            }
            if Lang::from_path(path).is_none() {
                return Err(format!(
                    "unsupported source file extension for '{path}' (expected .rs, .py, .pyi, .json, or .ll)"
                ));
            }
            if content.len() > MAX_FILE_BYTES {
                return Err(format!(
                    "file '{path}' exceeds max size ({} > {MAX_FILE_BYTES} bytes)",
                    content.len()
                ));
            }
            total_bytes = total_bytes
                .checked_add(content.len())
                .ok_or_else(|| "total source byte size overflow".to_string())?;
            if total_bytes > MAX_TOTAL_SOURCE_BYTES {
                return Err(format!(
                    "total source size exceeds limit ({total_bytes} > {MAX_TOTAL_SOURCE_BYTES} bytes)"
                ));
            }
        }

        if self.symbol_queries.len() > MAX_SYMBOL_QUERIES {
            return Err(format!(
                "too many symbol queries ({}): maximum is {MAX_SYMBOL_QUERIES}",
                self.symbol_queries.len()
            ));
        }
        for query in &self.symbol_queries {
            if query.is_empty()
                || query.trim().is_empty()
                || query.len() > MAX_SYMBOL_QUERY_LEN
                || query.chars().any(char::is_control)
            {
                return Err(format!("invalid symbol query {query:?}"));
            }
        }

        if self.span_samples.len() > MAX_SPAN_SAMPLES {
            return Err(format!(
                "too many span samples ({}): maximum is {MAX_SPAN_SAMPLES}",
                self.span_samples.len()
            ));
        }

        let mut cumulative_us = 0u64;
        for (idx, sample) in self.span_samples.iter().enumerate() {
            if sample.stack.is_empty() || sample.stack.len() > MAX_STACK_DEPTH {
                return Err(format!(
                    "span sample {idx}: stack depth {} must be in 1..={MAX_STACK_DEPTH}",
                    sample.stack.len()
                ));
            }
            for frame in &sample.stack {
                if frame.is_empty()
                    || frame.trim() != frame
                    || frame.len() > MAX_FRAME_NAME_LEN
                    || frame.contains(';')
                    || frame.chars().any(char::is_control)
                {
                    return Err(format!(
                        "span sample {idx}: invalid stack frame name {frame:?}"
                    ));
                }
            }
            if !sample.duration_ms.is_finite()
                || sample.duration_ms < 0.0
                || sample.duration_ms > MAX_SPAN_DURATION_MS
            {
                return Err(format!(
                    "span sample {idx}: invalid duration_ms {} (must be finite and in [0, {MAX_SPAN_DURATION_MS}])",
                    sample.duration_ms
                ));
            }
            let sample_us = ms_to_us(sample.duration_ms)?;
            cumulative_us = cumulative_us
                .checked_add(sample_us)
                .ok_or_else(|| format!("span sample {idx}: cumulative duration overflow"))?;
        }

        Ok(())
    }
}

/// Resolved definition record returned for a symbol query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolDefinitionMatch {
    pub name: String,
    pub kind: String,
    pub file: String,
    pub line: usize,
    pub scope: String,
    pub is_entry: bool,
}

/// Query outcome for a single requested symbol name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolQueryResult {
    pub query: String,
    pub definitions: Vec<SymbolDefinitionMatch>,
    pub reference_count: usize,
}

/// Per-span timing aggregate produced from `StackProfiler` and `LogHistogram`.
#[derive(Debug, Clone, PartialEq)]
pub struct SpanAggregate {
    pub name: String,
    pub sample_count: usize,
    pub self_ms: f64,
    pub total_ms: f64,
    pub mean_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub exceeds_budget: bool,
}

/// Aggregated profiler report across all frames and spans.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfilerReport {
    pub frame_budget_ms: f64,
    pub frame_count: usize,
    pub total_frame_ms: f64,
    pub mean_frame_ms: f64,
    pub p95_frame_ms: f64,
    pub max_frame_ms: f64,
    pub budget_overrun: bool,
    pub overrun_frame_count: usize,
    pub total_self_us: u64,
    pub spans: Vec<SpanAggregate>,
    pub folded_profile: String,
}

/// Combined snapshot returned and published to `AssetDb`.
#[derive(Debug, Clone, PartialEq)]
pub struct DevIntelSnapshot {
    pub project_name: String,
    pub file_count: usize,
    pub total_definitions: usize,
    pub total_references: usize,
    pub call_edge_sources: usize,
    /// An estimate from matching names. No compiler checked it.
    pub dead_function_count: usize,
    pub symbol_results: Vec<SymbolQueryResult>,
    pub profiler: ProfilerReport,
    pub json_uri: String,
    pub summary_uri: String,
    pub json_report: String,
    pub summary_text: String,
}

/// Indexes source files, aggregates profiler span/frame timings, detects budget
/// overruns, and publishes deterministic JSON + summary artifacts into `db`.
pub fn run_dev_intel_snapshot(
    req: &DevIntelRequest,
    db: &mut AssetDb,
) -> Result<DevIntelSnapshot, String> {
    req.validate()?;

    // 1. Semantic indexing in deterministic path order.
    let mut sorted_files: Vec<(&str, &str, Lang)> = req
        .files
        .iter()
        .map(|(path, src)| {
            let lang = Lang::from_path(path).expect("validated file extension");
            (path.as_str(), src.as_str(), lang)
        })
        .collect();
    sorted_files.sort_by_key(|(path, _, _)| *path);

    let index = SemanticIndex::build(&sorted_files);
    let dead_function_count = index.dead_functions().len();

    let mut unique_queries: Vec<&str> = req.symbol_queries.iter().map(String::as_str).collect();
    unique_queries.sort_unstable();
    unique_queries.dedup();

    let mut symbol_results = Vec::with_capacity(unique_queries.len());
    for query in unique_queries {
        let mut defs: Vec<SymbolDefinitionMatch> = index
            .definitions_named(query)
            .into_iter()
            .map(|d| SymbolDefinitionMatch {
                name: d.name.clone(),
                kind: symbol_kind_label(d.kind).to_string(),
                file: d.file.clone(),
                line: d.line,
                scope: d.scope.clone(),
                is_entry: d.is_entry,
            })
            .collect();
        defs.sort_by(|a, b| {
            a.file
                .cmp(&b.file)
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| a.scope.cmp(&b.scope))
                .then_with(|| a.name.cmp(&b.name))
        });
        let reference_count = index.references_named(query).len();
        symbol_results.push(SymbolQueryResult {
            query: query.to_string(),
            definitions: defs,
            reference_count,
        });
    }

    // 2. Profiler aggregation using `debugger_profiler::StackProfiler` + `LogHistogram`.
    let profiler_report = build_profiler_report(&req.span_samples, req.frame_budget_ms)?;

    // 3. Serialize deterministic canonical JSON and compact text summary.
    let json_uri = format!("dev://intel/{}/snapshot.json", req.project_name);
    let summary_uri = format!("dev://intel/{}/summary.txt", req.project_name);

    let mut snapshot = DevIntelSnapshot {
        project_name: req.project_name.clone(),
        file_count: sorted_files.len(),
        total_definitions: index.definitions.len(),
        total_references: index.references.len(),
        call_edge_sources: index.call_edges.len(),
        dead_function_count,
        symbol_results,
        profiler: profiler_report,
        json_uri: json_uri.clone(),
        summary_uri: summary_uri.clone(),
        json_report: String::new(),
        summary_text: String::new(),
    };

    snapshot.json_report = format_canonical_json(&snapshot);
    snapshot.summary_text = format_summary_text(&snapshot);

    // 4. Publish both reports to AssetDb with deterministic metadata.
    let mut base_meta = BTreeMap::new();
    base_meta.insert("schema".to_string(), SCHEMA_VERSION.to_string());
    base_meta.insert("project".to_string(), snapshot.project_name.clone());
    base_meta.insert(
        "budget_overrun".to_string(),
        snapshot.profiler.budget_overrun.to_string(),
    );
    base_meta.insert("file_count".to_string(), snapshot.file_count.to_string());
    base_meta.insert(
        "frame_count".to_string(),
        snapshot.profiler.frame_count.to_string(),
    );

    let mut json_meta = base_meta.clone();
    json_meta.insert("format".to_string(), "dev_intel_snapshot_json".to_string());
    json_meta.insert("content_type".to_string(), "application/json".to_string());
    db.upsert(
        &json_uri,
        AssetKind::Generic,
        snapshot.json_report.as_bytes().to_vec(),
        json_meta,
    );

    let mut summary_meta = base_meta;
    summary_meta.insert("format".to_string(), "dev_intel_summary_txt".to_string());
    summary_meta.insert("content_type".to_string(), "text/plain".to_string());
    db.upsert(
        &summary_uri,
        AssetKind::Generic,
        snapshot.summary_text.as_bytes().to_vec(),
        summary_meta,
    );

    Ok(snapshot)
}

fn build_profiler_report(
    samples: &[SpanSampleInput],
    frame_budget_ms: f64,
) -> Result<ProfilerReport, String> {
    let mut stack_profiler = StackProfiler::new();
    let mut frame_totals_us: BTreeMap<u64, u64> = BTreeMap::new();
    let mut span_samples_us: BTreeMap<String, Vec<u64>> = BTreeMap::new();

    for sample in samples {
        let duration_us = ms_to_us(sample.duration_ms)?;
        let stack_refs: Vec<&str> = sample.stack.iter().map(String::as_str).collect();
        stack_profiler.record_sample(&stack_refs, duration_us);

        let frame_entry = frame_totals_us.entry(sample.frame_index).or_insert(0);
        *frame_entry = frame_entry
            .checked_add(duration_us)
            .ok_or_else(|| "frame total duration overflow".to_string())?;

        // Record each unique frame in this stack once per sample so recursive
        // stacks do not double-count the same sample latency.
        let mut seen_frames = BTreeSet::new();
        for frame in &sample.stack {
            if seen_frames.insert(frame.as_str()) {
                span_samples_us
                    .entry(frame.clone())
                    .or_default()
                    .push(duration_us);
            }
        }
    }

    let totals = stack_profiler.function_totals();
    let mut spans = Vec::with_capacity(span_samples_us.len());
    for (name, durations_us) in &span_samples_us {
        let stats = totals.get(name).cloned().unwrap_or_default();
        let (mean_us, p95_us, max_us) = compute_distribution_us(durations_us)?;
        let max_ms = us_to_ms(max_us);
        spans.push(SpanAggregate {
            name: name.clone(),
            sample_count: durations_us.len(),
            self_ms: us_to_ms(stats.self_us),
            total_ms: us_to_ms(stats.total_us),
            mean_ms: mean_us / 1000.0,
            p95_ms: us_to_ms(p95_us),
            max_ms,
            exceeds_budget: max_ms > frame_budget_ms,
        });
    }

    let frame_durations: Vec<u64> = frame_totals_us.values().copied().collect();
    let frame_count = frame_durations.len();
    let total_frame_us: u64 = frame_durations.iter().copied().sum();
    let (mean_frame_us, p95_frame_us, max_frame_us) = if frame_durations.is_empty() {
        (0.0, 0, 0)
    } else {
        compute_distribution_us(&frame_durations)?
    };
    let overrun_frame_count = frame_durations
        .iter()
        .filter(|&&us| us_to_ms(us) > frame_budget_ms)
        .count();

    Ok(ProfilerReport {
        frame_budget_ms,
        frame_count,
        total_frame_ms: us_to_ms(total_frame_us),
        mean_frame_ms: mean_frame_us / 1000.0,
        p95_frame_ms: us_to_ms(p95_frame_us),
        max_frame_ms: us_to_ms(max_frame_us),
        budget_overrun: overrun_frame_count > 0,
        overrun_frame_count,
        total_self_us: stack_profiler.total_us,
        spans,
        folded_profile: stack_profiler.to_folded_text(),
    })
}

fn compute_distribution_us(values: &[u64]) -> Result<(f64, u64, u64), String> {
    if values.is_empty() {
        return Ok((0.0, 0, 0));
    }
    let max_val = values.iter().copied().max().unwrap_or(0);
    let mut hist = LogHistogram::new(HIST_SUB_BUCKET_BITS, max_val.max(1))
        .map_err(|e| format!("failed to build profiler histogram: {e}"))?;
    let mut sum = 0u128;
    for &v in values {
        hist.record(v)
            .map_err(|e| format!("failed to record profiler sample {v} us: {e}"))?;
        sum += u128::from(v);
    }
    let mean_us = sum as f64 / values.len() as f64;
    let p95_us = hist
        .quantile(0.95)
        .map_err(|e| format!("failed to compute p95 latency: {e}"))?;
    let max_us = hist.max().unwrap_or(0);
    Ok((mean_us, p95_us, max_us))
}

fn validate_project_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_PROJECT_NAME_LEN {
        return Err(format!(
            "invalid project name length {}: must be in 1..={MAX_PROJECT_NAME_LEN}",
            name.len()
        ));
    }
    if name == "." || name == ".." || name.contains("..") {
        return Err(format!(
            "invalid project name '{name}': path traversal sequences are not allowed"
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "invalid project name '{name}': only ASCII alphanumeric, '-', '_', and '.' are allowed"
        ));
    }
    if !name.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return Err(format!(
            "invalid project name '{name}': must contain at least one alphanumeric character"
        ));
    }
    Ok(())
}

fn validate_safe_rel_path(rel: &str) -> Result<(), String> {
    if rel.is_empty() || rel.len() > MAX_REL_PATH_LEN {
        return Err(format!(
            "invalid file path length {}: must be in 1..={MAX_REL_PATH_LEN}",
            rel.len()
        ));
    }
    if rel.starts_with('/')
        || rel.starts_with('\\')
        || rel.contains('\\')
        || rel.contains(':')
        || rel.chars().any(char::is_control)
        || rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!("unsafe relative source path '{rel}'"));
    }
    Ok(())
}

fn ms_to_us(ms: f64) -> Result<u64, String> {
    let scaled = (ms * 1000.0).round();
    if !scaled.is_finite() || scaled < 0.0 || scaled > u64::MAX as f64 {
        return Err(format!("duration {ms} ms cannot be represented in u64 us"));
    }
    Ok(scaled as u64)
}

fn us_to_ms(us: u64) -> f64 {
    us as f64 / 1000.0
}

fn symbol_kind_label(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::Function => "function",
        SymbolKind::Struct => "struct",
        SymbolKind::Enum => "enum",
        SymbolKind::Constant => "constant",
        SymbolKind::Local => "local",
        SymbolKind::Class => "class",
        SymbolKind::Trait => "trait",
        SymbolKind::TypeAlias => "type_alias",
        SymbolKind::Module => "module",
        SymbolKind::Key => "key",
    }
}

fn format_canonical_json(snap: &DevIntelSnapshot) -> String {
    let mut out = String::new();
    out.push('{');
    out.push_str(&format!(
        "\"schema\":{},\"project_name\":{},\"file_count\":{},\"code_intel\":{{\"total_definitions\":{},\"total_references\":{},\"call_edge_sources\":{},\"dead_function_count\":{},\"symbol_queries\":[",
        json_escape(SCHEMA_VERSION),
        json_escape(&snap.project_name),
        snap.file_count,
        snap.total_definitions,
        snap.total_references,
        snap.call_edge_sources,
        snap.dead_function_count,
    ));

    for (i, sq) in snap.symbol_results.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"query\":{},\"reference_count\":{},\"definitions\":[",
            json_escape(&sq.query),
            sq.reference_count
        ));
        for (j, d) in sq.definitions.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"name\":{},\"kind\":{},\"file\":{},\"line\":{},\"scope\":{},\"is_entry\":{}}}",
                json_escape(&d.name),
                json_escape(&d.kind),
                json_escape(&d.file),
                d.line,
                json_escape(&d.scope),
                d.is_entry
            ));
        }
        out.push_str("]}");
    }

    let p = &snap.profiler;
    out.push_str(&format!(
        "]}},\"profiler\":{{\"frame_budget_ms\":{:.3},\"frame_count\":{},\"total_frame_ms\":{:.3},\"mean_frame_ms\":{:.3},\"p95_frame_ms\":{:.3},\"max_frame_ms\":{:.3},\"budget_overrun\":{},\"overrun_frame_count\":{},\"total_self_us\":{},\"spans\":[",
        p.frame_budget_ms,
        p.frame_count,
        p.total_frame_ms,
        p.mean_frame_ms,
        p.p95_frame_ms,
        p.max_frame_ms,
        p.budget_overrun,
        p.overrun_frame_count,
        p.total_self_us,
    ));

    for (i, s) in p.spans.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"name\":{},\"sample_count\":{},\"self_ms\":{:.3},\"total_ms\":{:.3},\"mean_ms\":{:.3},\"p95_ms\":{:.3},\"max_ms\":{:.3},\"exceeds_budget\":{}}}",
            json_escape(&s.name),
            s.sample_count,
            s.self_ms,
            s.total_ms,
            s.mean_ms,
            s.p95_ms,
            s.max_ms,
            s.exceeds_budget
        ));
    }

    out.push_str(&format!(
        "],\"folded_profile\":{}}}}}",
        json_escape(&p.folded_profile)
    ));
    out
}

fn format_summary_text(snap: &DevIntelSnapshot) -> String {
    let p = &snap.profiler;
    let status = if p.budget_overrun { "OVERRUN" } else { "PASS" };
    let mut lines = Vec::new();
    lines.push(format!(
        "DevIntel Snapshot [{}] project={}",
        SCHEMA_VERSION, snap.project_name
    ));
    lines.push(format!(
        "CodeIntel: files={} defs={} refs={} call_sources={} unreached_fns_by_name={}",
        snap.file_count,
        snap.total_definitions,
        snap.total_references,
        snap.call_edge_sources,
        snap.dead_function_count
    ));
    for sq in &snap.symbol_results {
        if sq.definitions.is_empty() {
            lines.push(format!(
                "  symbol {}: 0 defs, {} refs",
                sq.query, sq.reference_count
            ));
        } else {
            let locs: Vec<String> = sq
                .definitions
                .iter()
                .map(|d| format!("{} {}:{}", d.kind, d.file, d.line))
                .collect();
            lines.push(format!(
                "  symbol {}: {} defs ({}), {} refs",
                sq.query,
                sq.definitions.len(),
                locs.join(", "),
                sq.reference_count
            ));
        }
    }
    lines.push(format!(
        "Profiler: status={status} budget={:.3}ms frames={} overruns={} total={:.3}ms mean={:.3}ms p95={:.3}ms max={:.3}ms",
        p.frame_budget_ms,
        p.frame_count,
        p.overrun_frame_count,
        p.total_frame_ms,
        p.mean_frame_ms,
        p.p95_frame_ms,
        p.max_frame_ms
    ));
    for s in &p.spans {
        let flag = if s.exceeds_budget { " [OVER]" } else { "" };
        lines.push(format!(
            "  span {}: n={} self={:.3}ms total={:.3}ms mean={:.3}ms p95={:.3}ms max={:.3}ms{flag}",
            s.name, s.sample_count, s.self_ms, s.total_ms, s.mean_ms, s.p95_ms, s.max_ms
        ));
    }
    lines.join("\n")
}
