//! Dev Code-Editor & Semantic Diagnostics Audit Bridge.
//!
//! Loads source files through `code_editor` (`TextBuffer` / `Document`,
//! `indent_detect`, `digest`, and incremental `CstDocument` when applicable),
//! indexes supported languages via `semantic_index::SemanticIndex`, computes
//! style, indentation, line-ending, complexity, syntax, and semantic hygiene
//! diagnostics, writes deterministic artifacts (SARIF 2.1.0 JSON, per-file
//! hotspot CSV, and audit summary JSON) atomically with rollback on error, and
//! registers all source and output assets in `asset_db::AssetDb` with explicit
//! dependency edges and provenance.
//!
//! This module intentionally imports only external workspace crates (no
//! `crate::` references) so it compiles both standalone in integration tests
//! and when re-exported from `desktop-studio/src/lib.rs`.

use asset_db::{AssetDb, AssetId, AssetKind, ProvenanceRecord};
use code_editor::digest::sha256_hex;
use code_editor::indent_detect::{
    DetectOptions, IndentStyle, LineEnding as IndentLineEnding, detect as detect_indent,
};
use code_editor::{
    CstDocument, Document, EditorConfig, LineEnding as BufferLineEnding, SyntaxLanguage, TextBuffer,
};
use semantic_index::{Lang, SemanticIndex, SymbolKind, TokKind, tokenize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Schema identifier embedded in emitted summary and SARIF properties.
pub const SCHEMA_VERSION: &str = "dev_diagnostics.v1";

/// SARIF specification version emitted in `diagnostics.sarif.json`.
pub const SARIF_VERSION: &str = "2.1.0";

/// JSON Schema URI for SARIF 2.1.0.
pub const SARIF_SCHEMA_URI: &str = "https://json.schemastore.org/sarif-2.1.0.json";

/// Tool identifier recorded in SARIF driver metadata and `AssetDb` provenance.
pub const TOOL_NAME: &str = "broadsword-dev-diagnostics-bridge";

/// Tool version recorded in SARIF driver metadata and `AssetDb` provenance.
pub const TOOL_VERSION: &str = "1.0.0";

/// Deterministic output filename for the SARIF 2.1.0 report.
pub const SARIF_FILENAME: &str = "diagnostics.sarif.json";

/// Deterministic output filename for the per-file hotspot CSV.
pub const HOTSPOT_CSV_FILENAME: &str = "hotspots.csv";

/// Deterministic output filename for the audit summary JSON.
pub const SUMMARY_JSON_FILENAME: &str = "audit_summary.json";

/// Maximum accepted project name length in bytes.
pub const MAX_PROJECT_NAME_LEN: usize = 64;

/// Maximum accepted relative source path length in bytes.
pub const MAX_REL_PATH_LEN: usize = 512;

/// Maximum number of source files accepted per audit run.
pub const MAX_FILES: usize = 256;

/// Default maximum byte size per source file (1 MiB).
pub const DEFAULT_MAX_FILE_BYTES: usize = 1024 * 1024;

/// Hard upper bound on configurable per-file byte limit (16 MiB).
pub const HARD_MAX_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Hard upper bound on combined source bytes across all files in one run (16 MiB).
pub const MAX_TOTAL_SOURCE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum configurable line-length threshold in Unicode scalar values.
pub const MAX_LINE_LENGTH_LIMIT: usize = 4_096;

/// Default line-length threshold in Unicode scalar values.
pub const DEFAULT_MAX_LINE_LENGTH: usize = 120;

/// Maximum configurable per-file complexity threshold.
pub const MAX_COMPLEXITY_THRESHOLD: usize = 10_000;

/// Default per-file complexity threshold.
pub const DEFAULT_MAX_COMPLEXITY: usize = 25;

/// Default fallback indentation width passed to `code_editor::indent_detect`.
pub const DEFAULT_INDENT_WIDTH: u8 = 4;

/// Maximum CST errors collected per file.
pub const MAX_CST_ERRORS_PER_FILE: usize = 64;

/// Default CST errors collected per file.
pub const DEFAULT_MAX_CST_ERRORS_PER_FILE: usize = 16;

/// Maximum lines inspected per file by `code_editor::indent_detect`.
pub const MAX_INDENT_DETECT_LINES: usize = 10_000;

/// Maximum total diagnostics emitted in a single report (fail-closed guard).
pub const MAX_DIAGNOSTICS_TOTAL: usize = 10_000;

/// Minimum indented lines required for `indent_detect` to infer a style.
const INDENT_MIN_LINES: usize = 2;

/// Process-unique sequence counter for atomic temp/backup filenames.
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// One UTF-8 source file supplied to the diagnostics bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevSourceFile {
    /// Safe POSIX-style relative path (e.g. `"src/lib.rs"`).
    pub path: String,
    /// Raw UTF-8 source contents.
    pub content: String,
}

impl DevSourceFile {
    pub fn new(path: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            content: content.into(),
        }
    }
}

/// Fail-closed specification driving [`run_dev_diagnostics_bridge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevDiagnosticsSpec {
    /// Safe project identifier (`[A-Za-z0-9._-]`, non-empty, no traversal).
    pub project_name: String,
    /// Source files to analyze. Must be non-empty.
    pub sources: Vec<DevSourceFile>,
    /// Maximum accepted source file count (must be in `1..=MAX_FILES`).
    pub max_files: usize,
    /// Maximum accepted byte length per source file (must be in `1..=HARD_MAX_FILE_BYTES`).
    pub max_bytes_per_source: usize,
    /// Maximum line length in characters before emitting `style/long-line` (in `1..=MAX_LINE_LENGTH_LIMIT`).
    pub max_line_length: usize,
    /// Maximum heuristic complexity score per file before emitting `complexity/high-file-complexity`.
    pub max_complexity: usize,
    /// Fallback indentation width passed to `code_editor::indent_detect` (in `1..=8`).
    pub default_indent_width: u8,
    /// Maximum CST syntax errors emitted per file (in `1..=MAX_CST_ERRORS_PER_FILE`).
    pub max_cst_errors_per_file: usize,
    /// Emit `style/todo-marker` diagnostics for TODO/FIXME/HACK/XXX markers.
    pub check_todo_markers: bool,
    /// Emit `style/trailing-whitespace` diagnostics.
    pub check_trailing_whitespace: bool,
    /// Emit `style/mixed-indentation` and `style/inconsistent-indentation` diagnostics.
    pub check_indentation: bool,
    /// Emit `style/mixed-line-endings` diagnostics.
    pub check_line_endings: bool,
    /// Emit `semantic/duplicate-symbol` and `semantic/unused-function` diagnostics.
    pub check_semantic_hygiene: bool,
    /// Emit `syntax/cst-error` diagnostics via `code_editor::CstDocument`.
    pub check_syntax: bool,
}

impl DevDiagnosticsSpec {
    /// Creates a specification with strict default limits and all diagnostic checks enabled.
    pub fn new(project_name: impl Into<String>, sources: Vec<DevSourceFile>) -> Self {
        Self {
            project_name: project_name.into(),
            sources,
            max_files: MAX_FILES,
            max_bytes_per_source: DEFAULT_MAX_FILE_BYTES,
            max_line_length: DEFAULT_MAX_LINE_LENGTH,
            max_complexity: DEFAULT_MAX_COMPLEXITY,
            default_indent_width: DEFAULT_INDENT_WIDTH,
            max_cst_errors_per_file: DEFAULT_MAX_CST_ERRORS_PER_FILE,
            check_todo_markers: true,
            check_trailing_whitespace: true,
            check_indentation: true,
            check_line_endings: true,
            check_semantic_hygiene: true,
            check_syntax: true,
        }
    }

    /// Validates all limits, names, paths, and source payloads fail-closed.
    pub fn validate(&self) -> Result<(), DevDiagnosticsError> {
        validate_project_name(&self.project_name)?;

        if self.max_files == 0 || self.max_files > MAX_FILES {
            return Err(DevDiagnosticsError::InvalidSpec(format!(
                "max_files {} must be in 1..={MAX_FILES}",
                self.max_files
            )));
        }
        if self.max_bytes_per_source == 0 || self.max_bytes_per_source > HARD_MAX_FILE_BYTES {
            return Err(DevDiagnosticsError::InvalidSpec(format!(
                "max_bytes_per_source {} must be in 1..={HARD_MAX_FILE_BYTES}",
                self.max_bytes_per_source
            )));
        }
        if self.max_line_length == 0 || self.max_line_length > MAX_LINE_LENGTH_LIMIT {
            return Err(DevDiagnosticsError::InvalidSpec(format!(
                "max_line_length {} must be in 1..={MAX_LINE_LENGTH_LIMIT}",
                self.max_line_length
            )));
        }
        if self.max_complexity == 0 || self.max_complexity > MAX_COMPLEXITY_THRESHOLD {
            return Err(DevDiagnosticsError::InvalidSpec(format!(
                "max_complexity {} must be in 1..={MAX_COMPLEXITY_THRESHOLD}",
                self.max_complexity
            )));
        }
        if !(1..=8).contains(&self.default_indent_width) {
            return Err(DevDiagnosticsError::InvalidSpec(format!(
                "default_indent_width {} must be in 1..=8",
                self.default_indent_width
            )));
        }
        if self.max_cst_errors_per_file == 0
            || self.max_cst_errors_per_file > MAX_CST_ERRORS_PER_FILE
        {
            return Err(DevDiagnosticsError::InvalidSpec(format!(
                "max_cst_errors_per_file {} must be in 1..={MAX_CST_ERRORS_PER_FILE}",
                self.max_cst_errors_per_file
            )));
        }

        if self.sources.is_empty() {
            return Err(DevDiagnosticsError::InvalidSpec(
                "sources must contain at least one file".to_string(),
            ));
        }
        if self.sources.len() > self.max_files {
            return Err(DevDiagnosticsError::TooManyFiles {
                count: self.sources.len(),
                max_files: self.max_files,
            });
        }

        let mut seen = BTreeSet::new();
        let mut total_bytes = 0usize;
        for src in &self.sources {
            validate_safe_rel_path(&src.path)?;
            if !seen.insert(src.path.as_str()) {
                return Err(DevDiagnosticsError::InvalidSpec(format!(
                    "duplicate source path '{}'",
                    src.path
                )));
            }
            let len = src.content.len();
            if len > self.max_bytes_per_source {
                return Err(DevDiagnosticsError::SourceTooLarge {
                    path: src.path.clone(),
                    bytes: len,
                    max_bytes: self.max_bytes_per_source,
                });
            }
            if src.content.as_bytes().contains(&0) {
                return Err(DevDiagnosticsError::InvalidSpec(format!(
                    "source '{}' contains NUL byte",
                    src.path
                )));
            }
            total_bytes = total_bytes.checked_add(len).ok_or_else(|| {
                DevDiagnosticsError::InvalidSpec("total source byte count overflow".to_string())
            })?;
            if total_bytes > MAX_TOTAL_SOURCE_BYTES {
                return Err(DevDiagnosticsError::InvalidSpec(format!(
                    "total source size {total_bytes} exceeds limit {MAX_TOTAL_SOURCE_BYTES}"
                )));
            }
        }

        Ok(())
    }
}

/// Severity level mapped directly onto SARIF 2.1.0 `level` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Note,
}

impl DiagnosticSeverity {
    pub const fn as_sarif_level(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Note => "note",
        }
    }
}

/// One deterministic diagnostic finding emitted by the audit pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticItem {
    pub rule_id: String,
    pub severity: DiagnosticSeverity,
    pub file: String,
    /// 1-based starting line number.
    pub line: usize,
    /// 1-based starting column number (Unicode scalar offset).
    pub column: usize,
    /// 1-based exclusive ending column number.
    pub end_column: usize,
    pub message: String,
}

/// Candidate duplicate non-local symbol definition detected across the audited set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateSymbolCandidate {
    pub name: String,
    pub kind: String,
    pub locations: Vec<String>,
}

/// Candidate unused / unreachable function reported by `semantic_index`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusedSymbolCandidate {
    pub name: String,
    pub file: String,
    pub line: usize,
    pub scope: String,
    pub reference_count: usize,
}

/// Per-file editor, syntax, semantic, and diagnostic metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct FileDiagnosticMetrics {
    pub path: String,
    pub language: String,
    pub bytes: usize,
    pub lines: usize,
    pub chars: usize,
    pub utf16_units: usize,
    pub has_bom: bool,
    pub line_ending: String,
    pub indent_style: String,
    pub indent_confidence: f64,
    pub sha256: String,
    pub symbol_defs: usize,
    pub symbol_refs: usize,
    pub cross_file_refs_in: usize,
    pub cross_file_refs_out: usize,
    pub syntax_errors: usize,
    pub fold_ranges: usize,
    pub complexity_score: usize,
    pub error_count: usize,
    pub warning_count: usize,
    pub note_count: usize,
    pub hotspot_score: usize,
}

/// Metadata for a single generated output artifact written to disk and `AssetDb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactRecord {
    pub filename: String,
    pub path: PathBuf,
    pub asset_uri: String,
    pub asset_id: AssetId,
    pub bytes: usize,
    pub sha256: String,
}

/// Structured audit report returned by [`run_dev_diagnostics_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct DevDiagnosticsReport {
    pub schema_version: String,
    pub project_name: String,
    pub file_count: usize,
    pub total_bytes: usize,
    pub total_lines: usize,
    pub total_symbol_defs: usize,
    pub total_symbol_refs: usize,
    pub cross_file_reference_count: usize,
    pub duplicate_symbols: Vec<DuplicateSymbolCandidate>,
    pub unused_functions: Vec<UnusedSymbolCandidate>,
    pub error_count: usize,
    pub warning_count: usize,
    pub note_count: usize,
    pub rule_counts: BTreeMap<String, usize>,
    pub files: Vec<FileDiagnosticMetrics>,
    pub diagnostics: Vec<DiagnosticItem>,
    pub source_asset_ids: BTreeMap<String, AssetId>,
    pub sarif_artifact: ArtifactRecord,
    pub hotspot_csv_artifact: ArtifactRecord,
    pub summary_json_artifact: ArtifactRecord,
    pub sarif_json: String,
    pub hotspot_csv: String,
    pub summary_json: String,
}

/// Fail-closed error type returned by [`run_dev_diagnostics_bridge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevDiagnosticsError {
    InvalidSpec(String),
    InvalidPath {
        path: String,
        reason: String,
    },
    SymlinkRejected {
        path: String,
    },
    SourceTooLarge {
        path: String,
        bytes: usize,
        max_bytes: usize,
    },
    TooManyFiles {
        count: usize,
        max_files: usize,
    },
    BufferError {
        path: String,
        message: String,
    },
    IndentError {
        path: String,
        message: String,
    },
    TooManyDiagnostics {
        count: usize,
        max: usize,
    },
    IoError {
        path: String,
        message: String,
    },
    AssetDbError(String),
}

impl fmt::Display for DevDiagnosticsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(msg) => write!(f, "invalid diagnostics spec: {msg}"),
            Self::InvalidPath { path, reason } => write!(f, "invalid path '{path}': {reason}"),
            Self::SymlinkRejected { path } => write!(f, "symlink rejected at '{path}'"),
            Self::SourceTooLarge {
                path,
                bytes,
                max_bytes,
            } => write!(
                f,
                "source '{path}' too large: {bytes} bytes exceeds limit {max_bytes}"
            ),
            Self::TooManyFiles { count, max_files } => {
                write!(f, "too many source files: {count} exceeds limit {max_files}")
            }
            Self::BufferError { path, message } => {
                write!(f, "buffer error in '{path}': {message}")
            }
            Self::IndentError { path, message } => {
                write!(f, "indentation analysis error in '{path}': {message}")
            }
            Self::TooManyDiagnostics { count, max } => {
                write!(f, "diagnostic count {count} exceeds limit {max}")
            }
            Self::IoError { path, message } => write!(f, "I/O error at '{path}': {message}"),
            Self::AssetDbError(msg) => write!(f, "asset database error: {msg}"),
        }
    }
}

impl std::error::Error for DevDiagnosticsError {}

struct RuleDescriptor {
    id: &'static str,
    name: &'static str,
    short_description: &'static str,
    default_level: DiagnosticSeverity,
}

const RULES: &[RuleDescriptor] = &[
    RuleDescriptor {
        id: "complexity/high-file-complexity",
        name: "HighFileComplexity",
        short_description: "File heuristic branch complexity exceeds configured threshold.",
        default_level: DiagnosticSeverity::Warning,
    },
    RuleDescriptor {
        id: "semantic/duplicate-symbol",
        name: "DuplicateSymbol",
        short_description: "Multiple non-local definitions share the same kind and name.",
        default_level: DiagnosticSeverity::Warning,
    },
    RuleDescriptor {
        id: "semantic/unused-function",
        name: "UnusedFunction",
        short_description: "Function is unreachable from entry points in the semantic index.",
        default_level: DiagnosticSeverity::Note,
    },
    RuleDescriptor {
        id: "style/inconsistent-indentation",
        name: "InconsistentIndentation",
        short_description: "Line indentation is not aligned with the detected indentation width.",
        default_level: DiagnosticSeverity::Note,
    },
    RuleDescriptor {
        id: "style/long-line",
        name: "LongLine",
        short_description: "Line length exceeds the configured maximum character limit.",
        default_level: DiagnosticSeverity::Warning,
    },
    RuleDescriptor {
        id: "style/mixed-indentation",
        name: "MixedIndentation",
        short_description: "File mixes leading tabs and leading spaces.",
        default_level: DiagnosticSeverity::Warning,
    },
    RuleDescriptor {
        id: "style/mixed-line-endings",
        name: "MixedLineEndings",
        short_description: "File contains more than one line-ending style.",
        default_level: DiagnosticSeverity::Warning,
    },
    RuleDescriptor {
        id: "style/todo-marker",
        name: "TodoMarker",
        short_description: "Line contains a TODO, FIXME, HACK, or XXX marker.",
        default_level: DiagnosticSeverity::Note,
    },
    RuleDescriptor {
        id: "style/trailing-whitespace",
        name: "TrailingWhitespace",
        short_description: "Line ends with trailing space or tab characters.",
        default_level: DiagnosticSeverity::Note,
    },
    RuleDescriptor {
        id: "syntax/cst-error",
        name: "CstSyntaxError",
        short_description: "Syntax error or missing token detected by CST parser.",
        default_level: DiagnosticSeverity::Error,
    },
];

/// Runs the full deterministic code-editor and semantic diagnostics audit bridge.
///
/// Validates `spec` and `out_dir` fail-closed before mutating disk state or
/// `db`, writes the three deterministic artifacts atomically with rollback on
/// error, and registers all source and derived artifacts with dependency edges
/// and SHA-256 provenance in `db`.
pub fn run_dev_diagnostics_bridge(
    spec: &DevDiagnosticsSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<DevDiagnosticsReport, DevDiagnosticsError> {
    spec.validate()?;
    validate_out_dir_path(out_dir)?;

    // Sort sources deterministically by relative path.
    let mut sorted_sources: Vec<&DevSourceFile> = spec.sources.iter().collect();
    sorted_sources.sort_by(|a, b| a.path.cmp(&b.path));

    let editor_cfg = EditorConfig {
        file_limit_bytes: spec.max_bytes_per_source,
        max_insert_bytes: spec.max_bytes_per_source,
        ..EditorConfig::default()
    };

    // 1. Semantic indexing across all supported languages in deterministic path order.
    let index_inputs: Vec<(&str, &str, Lang)> = sorted_sources
        .iter()
        .filter_map(|s| Lang::from_path(&s.path).map(|lang| (s.path.as_str(), s.content.as_str(), lang)))
        .collect();
    let sem_index = SemanticIndex::build(&index_inputs);

    // Precompute per-file symbol definition/reference counts and cross-file references.
    let mut defs_by_file: BTreeMap<&str, usize> = BTreeMap::new();
    let mut def_files_by_name: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for def in &sem_index.definitions {
        *defs_by_file.entry(def.file.as_str()).or_insert(0) += 1;
        if def.kind != SymbolKind::Local && def.kind != SymbolKind::Key {
            def_files_by_name
                .entry(def.name.as_str())
                .or_default()
                .insert(def.file.as_str());
        }
    }

    let mut refs_by_file: BTreeMap<&str, usize> = BTreeMap::new();
    let mut cross_refs_out: BTreeMap<&str, usize> = BTreeMap::new();
    let mut cross_refs_in: BTreeMap<&str, usize> = BTreeMap::new();
    let mut cross_file_reference_count = 0usize;
    let mut ref_count_by_name: BTreeMap<&str, usize> = BTreeMap::new();

    for r in &sem_index.references {
        *refs_by_file.entry(r.file.as_str()).or_insert(0) += 1;
        if r.is_definition {
            continue;
        }
        *ref_count_by_name.entry(r.name.as_str()).or_insert(0) += 1;
        if let Some(def_files) = def_files_by_name.get(r.name.as_str()) {
            let mut matched_other = false;
            for &def_file in def_files {
                if def_file != r.file.as_str() {
                    *cross_refs_in.entry(def_file).or_insert(0) += 1;
                    matched_other = true;
                }
            }
            if matched_other {
                *cross_refs_out.entry(r.file.as_str()).or_insert(0) += 1;
                cross_file_reference_count += 1;
            }
        }
    }

    // 2. Inspect each file with code_editor (`Document`/`TextBuffer`, `digest`, `indent_detect`, `CstDocument`).
    let mut diagnostics: Vec<DiagnosticItem> = Vec::new();
    let mut file_metrics: Vec<FileDiagnosticMetrics> = Vec::with_capacity(sorted_sources.len());
    let mut file_sha256s: BTreeMap<String, String> = BTreeMap::new();
    let mut total_bytes = 0usize;
    let mut total_lines = 0usize;

    for src in &sorted_sources {
        let lang_opt = Lang::from_path(&src.path);
        let lang_label = lang_label(lang_opt).to_string();
        let digest = sha256_hex(src.content.as_bytes());
        file_sha256s.insert(src.path.clone(), digest.clone());

        let doc = Document::from_str_with_config(&src.content, &editor_cfg);
        let buf = doc.buffer();
        let summary = buf.summary();
        let line_count = logical_line_count(&src.content, buf);
        let has_bom = buf.has_bom();
        let buf_line_ending = buf.line_ending();

        total_bytes += summary.bytes;
        total_lines += line_count;

        let indent_opts = DetectOptions {
            max_lines: MAX_INDENT_DETECT_LINES.min(line_count.max(1)),
            min_lines: INDENT_MIN_LINES,
            default_width: spec.default_indent_width,
        };
        let indent_report = detect_indent(&src.content, &indent_opts).map_err(|e| {
            DevDiagnosticsError::IndentError {
                path: src.path.clone(),
                message: e.to_string(),
            }
        })?;

        let is_mixed_eol = buf_line_ending == BufferLineEnding::Mixed
            || indent_report.line_ending == IndentLineEnding::Mixed;
        let line_ending_label = format_line_ending(buf_line_ending, indent_report.line_ending);
        let indent_style_label = format_indent_style(indent_report.style);

        let mut file_diags: Vec<DiagnosticItem> = Vec::new();

        // Mixed line endings diagnostic.
        if spec.check_line_endings && is_mixed_eol {
            check_diagnostic_cap(diagnostics.len(), file_diags.len())?;
            file_diags.push(DiagnosticItem {
                rule_id: "style/mixed-line-endings".to_string(),
                severity: DiagnosticSeverity::Warning,
                file: src.path.clone(),
                line: 1,
                column: 1,
                end_column: 2,
                message: "file contains mixed line-ending styles".to_string(),
            });
        }

        // Indentation diagnostics from code_editor::indent_detect.
        if spec.check_indentation {
            match indent_report.style {
                IndentStyle::Mixed { tabs, spaces } => {
                    let first_line = indent_report
                        .inconsistent_lines
                        .first()
                        .map(|idx| idx + 1)
                        .unwrap_or(1);
                    check_diagnostic_cap(diagnostics.len(), file_diags.len())?;
                    file_diags.push(DiagnosticItem {
                        rule_id: "style/mixed-indentation".to_string(),
                        severity: DiagnosticSeverity::Warning,
                        file: src.path.clone(),
                        line: first_line,
                        column: 1,
                        end_column: 2,
                        message: format!(
                            "mixed indentation detected ({tabs} tab-indented, {spaces} space-indented lines)"
                        ),
                    });
                }
                IndentStyle::Spaces(width) => {
                    for &zero_idx in &indent_report.inconsistent_lines {
                        check_diagnostic_cap(diagnostics.len(), file_diags.len())?;
                        file_diags.push(DiagnosticItem {
                            rule_id: "style/inconsistent-indentation".to_string(),
                            severity: DiagnosticSeverity::Note,
                            file: src.path.clone(),
                            line: zero_idx + 1,
                            column: 1,
                            end_column: 2,
                            message: format!(
                                "indentation width is not a multiple of detected {width} spaces"
                            ),
                        });
                    }
                }
                IndentStyle::Tabs => {}
            }
        }

        // Line-level style checks iterating via TextBuffer byte ranges (UTF-8 safe).
        for zero_line in 0..line_count {
            let range = buf
                .line_byte_range(zero_line)
                .map_err(|e| DevDiagnosticsError::BufferError {
                    path: src.path.clone(),
                    message: e.to_string(),
                })?;
            let raw_line = buf
                .slice_bytes(range)
                .map_err(|e| DevDiagnosticsError::BufferError {
                    path: src.path.clone(),
                    message: e.to_string(),
                })?;
            let line_text = raw_line.trim_end_matches('\r');
            let line_no = zero_line + 1;
            let char_len = line_text.chars().count();

            if char_len > spec.max_line_length {
                check_diagnostic_cap(diagnostics.len(), file_diags.len())?;
                file_diags.push(DiagnosticItem {
                    rule_id: "style/long-line".to_string(),
                    severity: DiagnosticSeverity::Warning,
                    file: src.path.clone(),
                    line: line_no,
                    column: spec.max_line_length + 1,
                    end_column: char_len + 1,
                    message: format!(
                        "line length {char_len} exceeds maximum {}",
                        spec.max_line_length
                    ),
                });
            }

            if spec.check_trailing_whitespace
                && let Some(ws_start_col) = trailing_whitespace_start_col(line_text)
            {
                check_diagnostic_cap(diagnostics.len(), file_diags.len())?;
                file_diags.push(DiagnosticItem {
                    rule_id: "style/trailing-whitespace".to_string(),
                    severity: DiagnosticSeverity::Note,
                    file: src.path.clone(),
                    line: line_no,
                    column: ws_start_col,
                    end_column: char_len + 1,
                    message: "line has trailing whitespace".to_string(),
                });
            }

            if spec.check_todo_markers {
                let remaining = MAX_DIAGNOSTICS_TOTAL
                    .saturating_sub(diagnostics.len().saturating_add(file_diags.len()));
                for (col, marker) in find_todo_markers_capped(line_text, remaining.saturating_add(1))
                {
                    check_diagnostic_cap(diagnostics.len(), file_diags.len())?;
                    file_diags.push(DiagnosticItem {
                        rule_id: "style/todo-marker".to_string(),
                        severity: DiagnosticSeverity::Note,
                        file: src.path.clone(),
                        line: line_no,
                        column: col,
                        end_column: col + marker.len(),
                        message: format!("found {marker} marker"),
                    });
                }
            }
        }

        // Optional CST parsing via code_editor::CstDocument.
        let mut syntax_errors = 0usize;
        let mut fold_ranges = 0usize;
        if let Some(syntax_lang) = SyntaxLanguage::from_path(&src.path)
            && let Ok(mut cst) = CstDocument::new(syntax_lang)
            && cst.parse_full(buf).is_ok()
        {
            fold_ranges = cst.fold_ranges().len();
            if spec.check_syntax && cst.has_errors() {
                let spans = cst.collect_errors(spec.max_cst_errors_per_file);
                syntax_errors = spans.len();
                for span in spans {
                    let start_col = span.start_col + 1;
                    let end_col = (span.end_col + 1).max(start_col + 1);
                    let desc = if span.is_missing {
                        format!("missing syntax token '{}'", span.kind)
                    } else {
                        format!("syntax error near '{}'", span.kind)
                    };
                    check_diagnostic_cap(diagnostics.len(), file_diags.len())?;
                    file_diags.push(DiagnosticItem {
                        rule_id: "syntax/cst-error".to_string(),
                        severity: DiagnosticSeverity::Error,
                        file: src.path.clone(),
                        line: span.start_line + 1,
                        column: start_col,
                        end_column: end_col,
                        message: desc,
                    });
                }
            }
        }

        // Heuristic per-file complexity score.
        let complexity_score = compute_complexity_score(&src.content, lang_opt);
        if complexity_score > spec.max_complexity {
            check_diagnostic_cap(diagnostics.len(), file_diags.len())?;
            file_diags.push(DiagnosticItem {
                rule_id: "complexity/high-file-complexity".to_string(),
                severity: DiagnosticSeverity::Warning,
                file: src.path.clone(),
                line: 1,
                column: 1,
                end_column: 2,
                message: format!(
                    "file complexity score {complexity_score} exceeds threshold {}",
                    spec.max_complexity
                ),
            });
        }

        let symbol_defs = defs_by_file.get(src.path.as_str()).copied().unwrap_or(0);
        let symbol_refs = refs_by_file.get(src.path.as_str()).copied().unwrap_or(0);
        let refs_in = cross_refs_in.get(src.path.as_str()).copied().unwrap_or(0);
        let refs_out = cross_refs_out.get(src.path.as_str()).copied().unwrap_or(0);

        file_metrics.push(FileDiagnosticMetrics {
            path: src.path.clone(),
            language: lang_label,
            bytes: summary.bytes,
            lines: line_count,
            chars: summary.chars,
            utf16_units: summary.utf16,
            has_bom,
            line_ending: line_ending_label,
            indent_style: indent_style_label,
            indent_confidence: sanitize_confidence(indent_report.confidence),
            sha256: digest,
            symbol_defs,
            symbol_refs,
            cross_file_refs_in: refs_in,
            cross_file_refs_out: refs_out,
            syntax_errors,
            fold_ranges,
            complexity_score,
            error_count: 0,
            warning_count: 0,
            note_count: 0,
            hotspot_score: 0,
        });

        diagnostics.extend(file_diags);
    }

    // 3. Semantic duplicate & unused symbol candidates.
    let mut duplicate_symbols = Vec::new();
    let mut unused_functions = Vec::new();

    if spec.check_semantic_hygiene {
        let mut grouped_defs: BTreeMap<(&str, &str), Vec<(&str, usize)>> = BTreeMap::new();
        for def in &sem_index.definitions {
            if def.kind == SymbolKind::Local || def.kind == SymbolKind::Key {
                continue;
            }
            grouped_defs
                .entry((symbol_kind_label(def.kind), def.name.as_str()))
                .or_default()
                .push((def.file.as_str(), def.line));
        }

        for ((kind, name), mut locs) in grouped_defs {
            if locs.len() > 1 {
                locs.sort_unstable();
                let formatted_locs: Vec<String> =
                    locs.iter().map(|(f, l)| format!("{f}:{l}")).collect();
                let (first_file, first_line) = locs[0];
                check_diagnostic_cap(0, diagnostics.len())?;
                diagnostics.push(DiagnosticItem {
                    rule_id: "semantic/duplicate-symbol".to_string(),
                    severity: DiagnosticSeverity::Warning,
                    file: first_file.to_string(),
                    line: first_line,
                    column: 1,
                    end_column: name.chars().count() + 1,
                    message: format!(
                        "duplicate {kind} symbol '{name}' defined at {}",
                        formatted_locs.join(", ")
                    ),
                });
                duplicate_symbols.push(DuplicateSymbolCandidate {
                    name: name.to_string(),
                    kind: kind.to_string(),
                    locations: formatted_locs,
                });
            }
        }

        let mut dead_fns = sem_index.dead_functions();
        dead_fns.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)).then_with(|| a.name.cmp(&b.name)));
        for def in dead_fns {
            let ref_count = ref_count_by_name.get(def.name.as_str()).copied().unwrap_or(0);
            check_diagnostic_cap(0, diagnostics.len())?;
            diagnostics.push(DiagnosticItem {
                rule_id: "semantic/unused-function".to_string(),
                severity: DiagnosticSeverity::Note,
                file: def.file.clone(),
                line: def.line,
                column: 1,
                end_column: def.name.chars().count() + 1,
                message: format!(
                    "function '{}' is unreachable from entry points (refs={ref_count})",
                    def.name
                ),
            });
            unused_functions.push(UnusedSymbolCandidate {
                name: def.name.clone(),
                file: def.file.clone(),
                line: def.line,
                scope: def.scope.clone(),
                reference_count: ref_count,
            });
        }
    }

    // 4. Canonical ordering of diagnostics and aggregation of counts & hotspot scores.
    diagnostics.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.column.cmp(&b.column))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
            .then_with(|| a.message.cmp(&b.message))
    });

    let mut rule_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut file_counts: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    let mut error_count = 0usize;
    let mut warning_count = 0usize;
    let mut note_count = 0usize;

    for diag in &diagnostics {
        *rule_counts.entry(diag.rule_id.clone()).or_insert(0) += 1;
        let entry = file_counts.entry(diag.file.as_str()).or_insert((0, 0, 0));
        match diag.severity {
            DiagnosticSeverity::Error => {
                error_count += 1;
                entry.0 += 1;
            }
            DiagnosticSeverity::Warning => {
                warning_count += 1;
                entry.1 += 1;
            }
            DiagnosticSeverity::Note => {
                note_count += 1;
                entry.2 += 1;
            }
        }
    }

    for fm in &mut file_metrics {
        let (e, w, n) = file_counts.get(fm.path.as_str()).copied().unwrap_or((0, 0, 0));
        fm.error_count = e;
        fm.warning_count = w;
        fm.note_count = n;
        let over_complexity = usize::from(fm.complexity_score > spec.max_complexity);
        fm.hotspot_score = e * 10 + w * 4 + n + fm.complexity_score * 2 + fm.syntax_errors * 8 + over_complexity * 5;
    }

    // Order file metrics by descending hotspot score, then ascending path.
    file_metrics.sort_by(|a, b| {
        b.hotspot_score
            .cmp(&a.hotspot_score)
            .then_with(|| a.path.cmp(&b.path))
    });

    // 5. Render deterministic artifact payloads.
    let sarif_json = format_sarif_json(spec, &file_metrics, &diagnostics);
    let hotspot_csv = format_hotspot_csv(&file_metrics);

    let sarif_sha256 = sha256_hex(sarif_json.as_bytes());
    let csv_sha256 = sha256_hex(hotspot_csv.as_bytes());

    let summary_json = format_summary_json(
        spec,
        total_bytes,
        total_lines,
        sem_index.definitions.len(),
        sem_index.references.len(),
        cross_file_reference_count,
        &duplicate_symbols,
        &unused_functions,
        error_count,
        warning_count,
        note_count,
        &rule_counts,
        &file_metrics,
        &sarif_sha256,
        sarif_json.len(),
        &csv_sha256,
        hotspot_csv.len(),
    );
    let summary_sha256 = sha256_hex(summary_json.as_bytes());

    // 6. Write artifacts atomically to out_dir with symlink checks and rollback on failure.
    let sarif_path = out_dir.join(SARIF_FILENAME);
    let csv_path = out_dir.join(HOTSPOT_CSV_FILENAME);
    let summary_path = out_dir.join(SUMMARY_JSON_FILENAME);

    let file_bundle = [
        (sarif_path.as_path(), sarif_json.as_bytes()),
        (csv_path.as_path(), hotspot_csv.as_bytes()),
        (summary_path.as_path(), summary_json.as_bytes()),
    ];
    let rollback_guard = commit_files_atomic(out_dir, &file_bundle)?;

    // 7. Register source and derived artifacts in AssetDb with dependency edges & provenance.
    //    If any AssetDb operation fails, roll back both AssetDb and disk artifacts.
    let mut staged_db = db.clone();
    let asset_result = register_in_asset_db(
        spec,
        &sorted_sources,
        &file_sha256s,
        &file_metrics,
        &sarif_json,
        &sarif_sha256,
        &hotspot_csv,
        &csv_sha256,
        &summary_json,
        &summary_sha256,
        error_count,
        warning_count,
        note_count,
        &mut staged_db,
    );

    let (source_asset_ids, sarif_id, csv_id, summary_id) = match asset_result {
        Ok(ids) => {
            *db = staged_db;
            rollback_guard.finalize();
            ids
        }
        Err(err) => return Err(rollback_guard.failed(err)),
    };

    let sarif_uri = format!("dev://diagnostics/{}/{SARIF_FILENAME}", spec.project_name);
    let csv_uri = format!("dev://diagnostics/{}/{HOTSPOT_CSV_FILENAME}", spec.project_name);
    let summary_uri = format!("dev://diagnostics/{}/{SUMMARY_JSON_FILENAME}", spec.project_name);

    Ok(DevDiagnosticsReport {
        schema_version: SCHEMA_VERSION.to_string(),
        project_name: spec.project_name.clone(),
        file_count: file_metrics.len(),
        total_bytes,
        total_lines,
        total_symbol_defs: sem_index.definitions.len(),
        total_symbol_refs: sem_index.references.len(),
        cross_file_reference_count,
        duplicate_symbols,
        unused_functions,
        error_count,
        warning_count,
        note_count,
        rule_counts,
        files: file_metrics,
        diagnostics,
        source_asset_ids,
        sarif_artifact: ArtifactRecord {
            filename: SARIF_FILENAME.to_string(),
            path: sarif_path,
            asset_uri: sarif_uri,
            asset_id: sarif_id,
            bytes: sarif_json.len(),
            sha256: sarif_sha256,
        },
        hotspot_csv_artifact: ArtifactRecord {
            filename: HOTSPOT_CSV_FILENAME.to_string(),
            path: csv_path,
            asset_uri: csv_uri,
            asset_id: csv_id,
            bytes: hotspot_csv.len(),
            sha256: csv_sha256,
        },
        summary_json_artifact: ArtifactRecord {
            filename: SUMMARY_JSON_FILENAME.to_string(),
            path: summary_path,
            asset_uri: summary_uri,
            asset_id: summary_id,
            bytes: summary_json.len(),
            sha256: summary_sha256,
        },
        sarif_json,
        hotspot_csv,
        summary_json,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DagNode {
    Existing(AssetId),
    New(usize),
}

fn dag_reaches(
    db: &AssetDb,
    pending_fwd: &BTreeMap<DagNode, Vec<DagNode>>,
    start: DagNode,
    target: DagNode,
) -> bool {
    let mut stack = vec![start];
    let mut visited = BTreeSet::new();
    visited.insert(start);
    while let Some(cur) = stack.pop() {
        if cur == target {
            return true;
        }
        if let DagNode::Existing(id) = cur {
            for next_id in db.dependencies(id) {
                let next = DagNode::Existing(next_id);
                if next == target {
                    return true;
                }
                if visited.insert(next) {
                    stack.push(next);
                }
            }
        }
        if let Some(pending) = pending_fwd.get(&cur) {
            for &next in pending {
                if next == target {
                    return true;
                }
                if visited.insert(next) {
                    stack.push(next);
                }
            }
        }
    }
    false
}

fn validate_sha256_hex_lowercase(hex: &str, context: &str) -> Result<(), DevDiagnosticsError> {
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(DevDiagnosticsError::AssetDbError(format!(
            "invalid sha256 hex '{hex}' for '{context}'"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn register_in_asset_db(
    spec: &DevDiagnosticsSpec,
    sorted_sources: &[&DevSourceFile],
    file_sha256s: &BTreeMap<String, String>,
    file_metrics: &[FileDiagnosticMetrics],
    sarif_json: &str,
    sarif_sha256: &str,
    hotspot_csv: &str,
    csv_sha256: &str,
    summary_json: &str,
    summary_sha256: &str,
    error_count: usize,
    warning_count: usize,
    note_count: usize,
    db: &mut AssetDb,
) -> Result<(BTreeMap<String, AssetId>, AssetId, AssetId, AssetId), DevDiagnosticsError> {
    let mut metrics_by_path: BTreeMap<&str, &FileDiagnosticMetrics> = BTreeMap::new();
    for fm in file_metrics {
        metrics_by_path.insert(fm.path.as_str(), fm);
    }

    let source_entries: Vec<(String, String)> = sorted_sources
        .iter()
        .map(|src| {
            let uri = format!(
                "dev://diagnostics/{}/sources/{}",
                spec.project_name, src.path
            );
            let sha = file_sha256s
                .get(&src.path)
                .cloned()
                .unwrap_or_else(|| sha256_hex(src.content.as_bytes()));
            (uri, sha)
        })
        .collect();
    let parent_hashes: Vec<String> = source_entries.iter().map(|(_, sha)| sha.clone()).collect();

    // Validate all provenance hashes before mutating AssetDb.
    for h in &parent_hashes {
        validate_sha256_hex_lowercase(h, "AssetDb provenance parent")?;
    }
    validate_sha256_hex_lowercase(sarif_sha256, "AssetDb provenance parent")?;
    validate_sha256_hex_lowercase(csv_sha256, "AssetDb provenance parent")?;

    let sarif_uri = format!("dev://diagnostics/{}/{SARIF_FILENAME}", spec.project_name);
    let csv_uri = format!("dev://diagnostics/{}/{HOTSPOT_CSV_FILENAME}", spec.project_name);
    let summary_uri = format!("dev://diagnostics/{}/{SUMMARY_JSON_FILENAME}", spec.project_name);

    // Pre-validate all planned dependency edges for cycles before mutating any record in db,
    // so existing payloads, metadata, versions, provenance, AssetIds, and edges remain untouched
    // when a cycle is detected.
    let mut next_new_idx = 0usize;
    let mut existing_count = 0usize;
    let mut map_node = |uri: &str| -> DagNode {
        if let Some(rec) = db.get_by_uri(uri) {
            existing_count += 1;
            DagNode::Existing(rec.id)
        } else {
            let node = DagNode::New(next_new_idx);
            next_new_idx += 1;
            node
        }
    };
    let source_nodes: Vec<DagNode> = source_entries
        .iter()
        .map(|(uri, _)| map_node(uri))
        .collect();
    let sarif_node = map_node(&sarif_uri);
    let csv_node = map_node(&csv_uri);
    let summary_node = map_node(&summary_uri);

    if existing_count >= 2 {
        let mut planned_edges: Vec<(DagNode, DagNode)> =
            Vec::with_capacity(source_nodes.len() * 2 + 2);
        for &src_node in &source_nodes {
            planned_edges.push((sarif_node, src_node));
            planned_edges.push((csv_node, src_node));
        }
        planned_edges.push((summary_node, sarif_node));
        planned_edges.push((summary_node, csv_node));

        let mut existing_deps_cache: BTreeMap<AssetId, BTreeSet<AssetId>> = BTreeMap::new();
        let mut pending_fwd: BTreeMap<DagNode, Vec<DagNode>> = BTreeMap::new();

        for (dep, target) in planned_edges {
            if let (DagNode::Existing(dep_id), DagNode::Existing(target_id)) = (dep, target) {
                let deps = existing_deps_cache
                    .entry(dep_id)
                    .or_insert_with(|| db.dependencies(dep_id).into_iter().collect());
                if deps.contains(&target_id) {
                    continue;
                }
            }
            if dep == target || dag_reaches(db, &pending_fwd, target, dep) {
                return Err(DevDiagnosticsError::AssetDbError(match (dep, target) {
                    (DagNode::Existing(from), DagNode::Existing(to)) => {
                        format!("dependency cycle detected adding {from:?} -> {to:?}")
                    }
                    _ => format!("dependency cycle detected adding {dep:?} -> {target:?}"),
                }));
            }
            pending_fwd.entry(dep).or_default().push(target);
        }
    }

    // Track URIs that did not previously exist and only truly newly added edges for rollback.
    let mut created_uris: Vec<String> = Vec::new();
    let mut added_edges: Vec<(AssetId, AssetId)> = Vec::new();
    let mut source_asset_ids: BTreeMap<String, AssetId> = BTreeMap::new();

    let res = (|| -> Result<(AssetId, AssetId, AssetId), DevDiagnosticsError> {
        for (src, (uri, sha)) in sorted_sources.iter().zip(source_entries) {
            let existed = db.get_by_uri(&uri).is_some();

            let mut meta = BTreeMap::new();
            meta.insert("schema".to_string(), SCHEMA_VERSION.to_string());
            meta.insert("project".to_string(), spec.project_name.clone());
            meta.insert("relative_path".to_string(), src.path.clone());
            meta.insert("sha256".to_string(), sha);
            if let Some(fm) = metrics_by_path.get(src.path.as_str()) {
                meta.insert("language".to_string(), fm.language.clone());
                meta.insert("line_ending".to_string(), fm.line_ending.clone());
                meta.insert("indent_style".to_string(), fm.indent_style.clone());
                meta.insert("bytes".to_string(), fm.bytes.to_string());
                meta.insert("lines".to_string(), fm.lines.to_string());
            }

            let id = db.upsert(
                uri.clone(),
                AssetKind::Script,
                src.content.as_bytes().to_vec(),
                meta,
            );
            if !existed {
                created_uris.push(uri);
            }
            source_asset_ids.insert(src.path.clone(), id);
        }

        let mut base_meta = BTreeMap::new();
        base_meta.insert("schema".to_string(), SCHEMA_VERSION.to_string());
        base_meta.insert("project".to_string(), spec.project_name.clone());
        base_meta.insert("file_count".to_string(), sorted_sources.len().to_string());
        base_meta.insert("error_count".to_string(), error_count.to_string());
        base_meta.insert("warning_count".to_string(), warning_count.to_string());
        base_meta.insert("note_count".to_string(), note_count.to_string());

        let sarif_existed = db.get_by_uri(&sarif_uri).is_some();
        let mut sarif_meta = base_meta.clone();
        sarif_meta.insert("format".to_string(), "sarif_2_1_0".to_string());
        sarif_meta.insert("content_type".to_string(), "application/sarif+json".to_string());
        sarif_meta.insert("sha256".to_string(), sarif_sha256.to_string());
        let sarif_id = db.upsert(
            sarif_uri.clone(),
            AssetKind::Generic,
            sarif_json.as_bytes().to_vec(),
            sarif_meta,
        );
        if !sarif_existed {
            created_uris.push(sarif_uri);
        }

        let csv_existed = db.get_by_uri(&csv_uri).is_some();
        let mut csv_meta = base_meta.clone();
        csv_meta.insert("format".to_string(), "dev_diagnostics_hotspots_csv".to_string());
        csv_meta.insert("content_type".to_string(), "text/csv".to_string());
        csv_meta.insert("sha256".to_string(), csv_sha256.to_string());
        let csv_id = db.upsert(
            csv_uri.clone(),
            AssetKind::Generic,
            hotspot_csv.as_bytes().to_vec(),
            csv_meta,
        );
        if !csv_existed {
            created_uris.push(csv_uri);
        }

        let summary_existed = db.get_by_uri(&summary_uri).is_some();
        let mut summary_meta = base_meta;
        summary_meta.insert("format".to_string(), "dev_diagnostics_summary_json".to_string());
        summary_meta.insert("content_type".to_string(), "application/json".to_string());
        summary_meta.insert("sha256".to_string(), summary_sha256.to_string());
        let summary_id = db.upsert(
            summary_uri.clone(),
            AssetKind::Generic,
            summary_json.as_bytes().to_vec(),
            summary_meta,
        );
        if !summary_existed {
            created_uris.push(summary_uri);
        }

        // Wire dependency edges: sarif & csv depend on every source; summary depends on sarif & csv.
        // Record only edges that did not already exist so rollback never deletes pre-existing edges.
        let sarif_existing: BTreeSet<AssetId> = db.dependencies(sarif_id).into_iter().collect();
        let csv_existing: BTreeSet<AssetId> = db.dependencies(csv_id).into_iter().collect();
        let summary_existing: BTreeSet<AssetId> = db.dependencies(summary_id).into_iter().collect();

        for &src_id in source_asset_ids.values() {
            if !sarif_existing.contains(&src_id) {
                db.add_dependency(sarif_id, src_id)
                    .map_err(|e| DevDiagnosticsError::AssetDbError(e.to_string()))?;
                added_edges.push((sarif_id, src_id));
            }
            if !csv_existing.contains(&src_id) {
                db.add_dependency(csv_id, src_id)
                    .map_err(|e| DevDiagnosticsError::AssetDbError(e.to_string()))?;
                added_edges.push((csv_id, src_id));
            }
        }
        if !summary_existing.contains(&sarif_id) {
            db.add_dependency(summary_id, sarif_id)
                .map_err(|e| DevDiagnosticsError::AssetDbError(e.to_string()))?;
            added_edges.push((summary_id, sarif_id));
        }
        if !summary_existing.contains(&csv_id) {
            db.add_dependency(summary_id, csv_id)
                .map_err(|e| DevDiagnosticsError::AssetDbError(e.to_string()))?;
            added_edges.push((summary_id, csv_id));
        }

        let mut prov_params = BTreeMap::new();
        prov_params.insert("project".to_string(), spec.project_name.clone());
        prov_params.insert("max_line_length".to_string(), spec.max_line_length.to_string());
        prov_params.insert("max_complexity".to_string(), spec.max_complexity.to_string());

        db.set_provenance(
            sarif_id,
            ProvenanceRecord::new(
                TOOL_NAME,
                TOOL_VERSION,
                format!("{SCHEMA_VERSION}:sarif"),
                parent_hashes.clone(),
                prov_params.clone(),
            ),
        )
        .map_err(|e| DevDiagnosticsError::AssetDbError(e.to_string()))?;

        db.set_provenance(
            csv_id,
            ProvenanceRecord::new(
                TOOL_NAME,
                TOOL_VERSION,
                format!("{SCHEMA_VERSION}:hotspots_csv"),
                parent_hashes,
                prov_params.clone(),
            ),
        )
        .map_err(|e| DevDiagnosticsError::AssetDbError(e.to_string()))?;

        db.set_provenance(
            summary_id,
            ProvenanceRecord::new(
                TOOL_NAME,
                TOOL_VERSION,
                format!("{SCHEMA_VERSION}:summary_json"),
                vec![sarif_sha256.to_string(), csv_sha256.to_string()],
                prov_params,
            ),
        )
        .map_err(|e| DevDiagnosticsError::AssetDbError(e.to_string()))?;

        Ok((sarif_id, csv_id, summary_id))
    })();

    match res {
        Ok((sarif_id, csv_id, summary_id)) => {
            Ok((source_asset_ids, sarif_id, csv_id, summary_id))
        }
        Err(err) => {
            for (dep, target) in added_edges.into_iter().rev() {
                db.remove_dependency(dep, target);
            }
            for uri in created_uris.into_iter().rev() {
                db.remove_by_uri(&uri);
            }
            Err(err)
        }
    }
}

// ---------------------------------------------------------------------------
// Validation & safe filesystem atomic commit / rollback helpers
// ---------------------------------------------------------------------------

fn validate_project_name(name: &str) -> Result<(), DevDiagnosticsError> {
    if name.is_empty() || name.len() > MAX_PROJECT_NAME_LEN {
        return Err(DevDiagnosticsError::InvalidSpec(format!(
            "project_name length {} must be in 1..={MAX_PROJECT_NAME_LEN}",
            name.len()
        )));
    }
    if name == "." || name == ".." || name.contains("..") {
        return Err(DevDiagnosticsError::InvalidPath {
            path: name.to_string(),
            reason: "path traversal sequences are not allowed in project_name".to_string(),
        });
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(DevDiagnosticsError::InvalidSpec(format!(
            "project_name '{name}' may contain only ASCII alphanumeric, '-', '_', and '.'"
        )));
    }
    if !name.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return Err(DevDiagnosticsError::InvalidSpec(format!(
            "project_name '{name}' must contain at least one alphanumeric character"
        )));
    }
    Ok(())
}

fn validate_safe_rel_path(rel: &str) -> Result<(), DevDiagnosticsError> {
    if rel.is_empty() || rel.len() > MAX_REL_PATH_LEN {
        return Err(DevDiagnosticsError::InvalidPath {
            path: rel.to_string(),
            reason: format!("relative path length must be in 1..={MAX_REL_PATH_LEN}"),
        });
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
        return Err(DevDiagnosticsError::InvalidPath {
            path: rel.to_string(),
            reason: "unsafe relative source path".to_string(),
        });
    }
    Ok(())
}

fn validate_out_dir_path(out_dir: &Path) -> Result<(), DevDiagnosticsError> {
    let display = out_dir.display().to_string();
    if display.is_empty() {
        return Err(DevDiagnosticsError::InvalidPath {
            path: display,
            reason: "output directory path must not be empty".to_string(),
        });
    }
    if display.chars().any(char::is_control) {
        return Err(DevDiagnosticsError::InvalidPath {
            path: display,
            reason: "output directory path must not contain control characters".to_string(),
        });
    }
    for comp in out_dir.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(DevDiagnosticsError::InvalidPath {
                path: display,
                reason: "output directory path must not contain '..'".to_string(),
            });
        }
    }
    Ok(())
}

fn ensure_safe_out_dir(out_dir: &Path) -> Result<Vec<PathBuf>, DevDiagnosticsError> {
    let mut created_dirs = Vec::new();
    match fs::symlink_metadata(out_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(DevDiagnosticsError::SymlinkRejected {
                    path: out_dir.display().to_string(),
                });
            }
            if !meta.file_type().is_dir() {
                return Err(DevDiagnosticsError::InvalidPath {
                    path: out_dir.display().to_string(),
                    reason: "output path exists and is not a directory".to_string(),
                });
            }
            return Ok(created_dirs);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(DevDiagnosticsError::IoError {
                path: out_dir.display().to_string(),
                message: e.to_string(),
            });
        }
    }

    // Walk ancestors up to the first existing directory, reject symlinks on every existing
    // directory we step into, and create missing subdirectories one by one.
    let mut missing = Vec::new();
    let mut cursor = out_dir.to_path_buf();
    loop {
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(DevDiagnosticsError::SymlinkRejected {
                        path: cursor.display().to_string(),
                    });
                }
                if !meta.file_type().is_dir() {
                    return Err(DevDiagnosticsError::InvalidPath {
                        path: cursor.display().to_string(),
                        reason: "existing ancestor is not a directory".to_string(),
                    });
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(cursor.clone());
                if !cursor.pop() || cursor.as_os_str().is_empty() {
                    break;
                }
            }
            Err(e) => {
                return Err(DevDiagnosticsError::IoError {
                    path: cursor.display().to_string(),
                    message: e.to_string(),
                });
            }
        }
    }

    for dir in missing.into_iter().rev() {
        if let Err(e) = fs::create_dir(&dir) {
            for created in created_dirs.into_iter().rev() {
                let _ = fs::remove_dir(&created);
            }
            return Err(DevDiagnosticsError::IoError {
                path: dir.display().to_string(),
                message: e.to_string(),
            });
        }
        created_dirs.push(dir);
    }

    Ok(created_dirs)
}

fn ensure_target_not_symlink_or_dir(
    target: &Path,
) -> Result<Option<fs::Metadata>, DevDiagnosticsError> {
    match fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(DevDiagnosticsError::SymlinkRejected {
                    path: target.display().to_string(),
                });
            }
            if !meta.file_type().is_file() {
                return Err(DevDiagnosticsError::InvalidPath {
                    path: target.display().to_string(),
                    reason: "target artifact path exists and is not a regular file".to_string(),
                });
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(DevDiagnosticsError::IoError {
            path: target.display().to_string(),
            message: e.to_string(),
        }),
    }
}

#[derive(Clone)]
struct TrackedFile {
    id: foundation::file_id::FileId,
    meta: fs::Metadata,
}

impl TrackedFile {
    fn from_path(path: &Path) -> std::io::Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        let id = foundation::file_id::FileId::from_path(path)?;
        Ok(Self { id, meta })
    }

    fn from_file(file: &fs::File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let id = foundation::file_id::FileId::from_file(file)?;
        Ok(Self { id, meta })
    }
}

// Keep the original file identity until registration succeeds. The backup must
// also be tracked when installation of its replacement has not yet succeeded.
struct DiagnosticSwap<'a> {
    target: PathBuf,
    backup: Option<(PathBuf, TrackedFile)>,
    installed: Option<(&'a [u8], TrackedFile)>,
}

fn same_file(a: &TrackedFile, b: &TrackedFile) -> bool {
    a.id == b.id && a.meta.is_file() && b.meta.is_file()
}

fn same_artifact(a: &TrackedFile, b: &TrackedFile) -> bool {
    same_file(a, b)
        && a.meta.len() == b.meta.len()
        && a.meta.permissions() == b.meta.permissions()
        && a.meta.modified().ok() == b.meta.modified().ok()
}

fn capture_renamed(path: &Path, owner: &mut TrackedFile) -> std::io::Result<()> {
    let current = TrackedFile::from_path(path)?;
    if !same_artifact(&current, owner) {
        return Err(std::io::Error::other("artifact changed during rename"));
    }
    *owner = current;
    Ok(())
}

// Exclusively reserve the recovery name before moving the old file. A collision
// with an earlier recovery file must never overwrite that earlier version.
fn save_original(target: &Path, bak: &Path) -> std::io::Result<()> {
    let reserved = TrackedFile::from_file(&fs::File::create_new(bak)?)?;
    if let Err(error) = fs::rename(target, bak) {
        if TrackedFile::from_path(bak).is_ok_and(|meta| same_artifact(&meta, &reserved)) {
            let _ = fs::remove_file(bak);
        }
        return Err(error);
    }
    Ok(())
}

impl DiagnosticSwap<'_> {
    fn restore(&self) -> std::io::Result<()> {
        let path = &self.target;
        let present = match TrackedFile::from_path(path) {
            Ok(meta) => {
                let Some((bytes, installed)) = &self.installed else {
                    return Err(std::io::Error::other("a new occupant appeared"));
                };
                if !same_artifact(&meta, installed) || fs::read(path)?.as_slice() != *bytes {
                    return Err(std::io::Error::other("the installed artifact changed"));
                }
                true
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => return Err(err),
        };
        if let Some((backup, original)) = &self.backup {
            if !same_artifact(&TrackedFile::from_path(backup)?, original) {
                return Err(std::io::Error::other("the backup changed"));
            }
            fs::rename(backup, path)?;
        } else if present {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

struct CommitRollbackGuard<'a> {
    committed_entries: Vec<DiagnosticSwap<'a>>,
    created_dirs: Vec<PathBuf>,
    finalized: bool,
}

impl CommitRollbackGuard<'_> {
    fn finalize(mut self) {
        self.finalized = true;
        for entry in self.committed_entries.drain(..) {
            if let Some((path, original)) = entry.backup {
                let cleanup = TrackedFile::from_path(&path).and_then(|meta| {
                    if !same_artifact(&meta, &original) {
                        return Err(std::io::Error::other("backup changed"));
                    }
                    fs::remove_file(&path)
                });
                if let Err(e) = cleanup {
                    let _ = writeln!(
                        std::io::stderr(),
                        "diagnostics published, backup cleanup failed at {}: {e}",
                        path.display()
                    );
                }
            }
        }
    }

    fn rollback(&mut self) -> Vec<String> {
        self.finalized = true;
        let mut errors = Vec::new();
        for entry in self.committed_entries.drain(..).rev() {
            if let Err(err) = entry.restore() {
                let mut detail = format!("could not restore {}: {err}", entry.target.display());
                if let Some((backup, _)) = &entry.backup {
                    detail.push_str(&format!(". Recover the original at {}", backup.display()));
                }
                errors.push(detail);
            }
        }
        for dir in self.created_dirs.drain(..).rev() {
            if let Err(err) = fs::remove_dir(&dir)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                errors.push(format!("could not remove {}: {err}", dir.display()));
            }
        }
        errors
    }

    fn failed(mut self, mut error: DevDiagnosticsError) -> DevDiagnosticsError {
        let failures = self.rollback();
        if !failures.is_empty() {
            let detail = format!(". Rollback incomplete. {}", failures.join(". "));
            match &mut error {
                DevDiagnosticsError::IoError { message, .. }
                | DevDiagnosticsError::AssetDbError(message) => message.push_str(&detail),
                DevDiagnosticsError::InvalidPath { reason, .. } => reason.push_str(&detail),
                DevDiagnosticsError::SymlinkRejected { path } => {
                    return DevDiagnosticsError::IoError {
                        path: path.clone(),
                        message: format!("symlink rejected{detail}"),
                    };
                }
                _ => {
                    let _ = writeln!(std::io::stderr(), "{error}{detail}");
                }
            }
        }
        error
    }
}

impl Drop for CommitRollbackGuard<'_> {
    fn drop(&mut self) {
        if !self.finalized {
            for error in self.rollback() {
                let _ = writeln!(std::io::stderr(), "diagnostics rollback: {error}");
            }
        }
    }
}

fn commit_files_atomic<'a>(
    out_dir: &Path,
    entries: &[(&Path, &'a [u8])],
) -> Result<CommitRollbackGuard<'a>, DevDiagnosticsError> {
    let mut guard = CommitRollbackGuard {
        committed_entries: Vec::with_capacity(entries.len()),
        created_dirs: ensure_safe_out_dir(out_dir)?,
        finalized: false,
    };
    let mut originals = Vec::with_capacity(entries.len());
    for &(target, _) in entries {
        let old = match ensure_target_not_symlink_or_dir(target)? {
            Some(meta) => Some(TrackedFile {
                id: foundation::file_id::FileId::from_path(target).map_err(|e| {
                    DevDiagnosticsError::IoError {
                        path: target.display().to_string(),
                        message: e.to_string(),
                    }
                })?,
                meta,
            }),
            None => None,
        };
        originals.push(old);
    }

    // Record only names that this transaction successfully created.
    let pid = std::process::id();
    let mut staged = Vec::with_capacity(entries.len());
    let mut placed = 0;
    let result = (|| {
        for &(target, bytes) in entries {
            let name = target.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
                DevDiagnosticsError::InvalidPath {
                    path: target.display().to_string(),
                    reason: "invalid UTF-8 artifact filename".into(),
                }
            })?;
            let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = out_dir.join(format!(".tmp.{name}.{pid}.{seq}"));
            let io_error = |e: std::io::Error| DevDiagnosticsError::IoError {
                path: tmp.display().to_string(),
                message: e.to_string(),
            };
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(io_error)?;
            let written = file.write_all(bytes).and_then(|()| file.sync_all());
            let identity = TrackedFile::from_file(&file).map_err(io_error)?;
            drop(file);
            let meta = TrackedFile::from_path(&tmp).map_err(io_error)?;
            if !same_file(&meta, &identity) {
                return Err(io_error(std::io::Error::other("staged artifact replaced")));
            }
            staged.push((tmp.clone(), name, meta));
            written.map_err(io_error)?;
        }
        for ((&(target, bytes), original), (tmp, name, staged_meta)) in
            entries.iter().zip(originals).zip(&staged)
        {
            let io_error = |message| DevDiagnosticsError::IoError {
                path: target.display().to_string(),
                message,
            };
            let backup = if let Some(old) = original {
                let current = ensure_target_not_symlink_or_dir(target)?;
                if !current.is_some_and(|meta| {
                    foundation::file_id::FileId::from_path(target)
                        .is_ok_and(|id| same_artifact(&TrackedFile { id, meta }, &old))
                }) {
                    return Err(io_error("existing artifact changed before backup".into()));
                }
                let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
                let bak = out_dir.join(format!(".bak.{name}.{pid}.{seq}"));
                save_original(target, &bak).map_err(|err| {
                    io_error(format!(
                        "failed to back up existing artifact to {}: {err}",
                        bak.display()
                    ))
                })?;
                Some((bak, old))
            } else {
                None
            };
            guard.committed_entries.push(DiagnosticSwap {
                target: target.into(),
                backup,
                installed: None,
            });
            let swap = guard.committed_entries.last_mut().expect("tracked swap");
            if let Some((path, owner)) = &mut swap.backup {
                capture_renamed(path, owner)
                    .map_err(|e| io_error(format!("{}: {e}", path.display())))?;
            }
            if ensure_target_not_symlink_or_dir(target)?.is_some() {
                return Err(io_error("target appeared before commit".into()));
            }
            let current = TrackedFile::from_path(tmp)
                .map_err(|e| io_error(format!("{}: {e}", tmp.display())))?;
            if !same_artifact(&current, staged_meta) {
                return Err(io_error(format!(
                    "staged artifact changed: {}",
                    tmp.display()
                )));
            }
            fs::rename(tmp, target)
                .map_err(|e| io_error(format!("failed to commit artifact: {e}")))?;
            placed += 1;
            let (_, owner) = swap.installed.insert((bytes, staged_meta.clone()));
            capture_renamed(target, owner).map_err(|e| io_error(e.to_string()))?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        for (tmp, _, meta) in &staged[placed..] {
            if TrackedFile::from_path(tmp).is_ok_and(|now| same_artifact(&now, meta)) {
                let _ = fs::remove_file(tmp);
            }
        }
        return Err(guard.failed(error));
    }
    Ok(guard)
}

// ---------------------------------------------------------------------------
// Text, style, and complexity inspection helpers
// ---------------------------------------------------------------------------

fn logical_line_count(text: &str, buf: &TextBuffer) -> usize {
    if text.is_empty() {
        return 0;
    }
    let raw = buf.len_lines();
    if text.ends_with('\n') {
        raw.saturating_sub(1)
    } else {
        raw
    }
}

fn trailing_whitespace_start_col(line: &str) -> Option<usize> {
    let trimmed = line.trim_end_matches([' ', '\t']);
    if trimmed.len() == line.len() {
        None
    } else {
        Some(trimmed.chars().count() + 1)
    }
}

fn check_diagnostic_cap(
    existing_count: usize,
    pending_count: usize,
) -> Result<(), DevDiagnosticsError> {
    let next_count = existing_count
        .saturating_add(pending_count)
        .saturating_add(1);
    if next_count > MAX_DIAGNOSTICS_TOTAL {
        return Err(DevDiagnosticsError::TooManyDiagnostics {
            count: next_count,
            max: MAX_DIAGNOSTICS_TOTAL,
        });
    }
    Ok(())
}

#[cfg(test)]
fn find_todo_markers(line: &str) -> Vec<(usize, &'static str)> {
    find_todo_markers_capped(line, usize::MAX)
}

fn find_todo_markers_capped(line: &str, max_hits: usize) -> Vec<(usize, &'static str)> {
    const MARKERS: &[&str] = &["TODO", "FIXME", "HACK", "XXX"];
    if max_hits == 0 {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let bytes = line.as_bytes();
    let mut byte_idx = 0usize;
    let mut col = 1usize;

    while byte_idx < bytes.len() {
        let mut matched: Option<&'static str> = None;
        for &marker in MARKERS {
            let mlen = marker.len();
            if byte_idx + mlen <= bytes.len() && &bytes[byte_idx..byte_idx + mlen] == marker.as_bytes() {
                let prev_is_word = byte_idx > 0
                    && (bytes[byte_idx - 1].is_ascii_alphanumeric() || bytes[byte_idx - 1] == b'_');
                let next_is_word = byte_idx + mlen < bytes.len()
                    && (bytes[byte_idx + mlen].is_ascii_alphanumeric()
                        || bytes[byte_idx + mlen] == b'_');
                if !prev_is_word && !next_is_word {
                    matched = Some(marker);
                    break;
                }
            }
        }

        if let Some(marker) = matched {
            hits.push((col, marker));
            if hits.len() >= max_hits {
                break;
            }
            byte_idx += marker.len();
            col += marker.len();
            continue;
        }

        let ch_len = line[byte_idx..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        byte_idx += ch_len;
        col += 1;
    }

    hits
}

fn compute_complexity_score(src: &str, lang: Option<Lang>) -> usize {
    let mut score = 1usize;
    if let Some(l) = lang {
        if l == Lang::Json {
            return 1;
        }
        let tokens = tokenize(src, l);
        let bytes = src.as_bytes();
        for tok in &tokens {
            match tok.kind {
                TokKind::Ident => match (l, tok.text.as_str()) {
                    (
                        Lang::Rust,
                        "if" | "for" | "while" | "loop" | "match",
                    ) => score += 1,
                    (
                        Lang::Python,
                        "if" | "elif" | "for" | "while" | "except" | "and" | "or",
                    ) => score += 1,
                    (Lang::Ll, "br" | "switch" | "if" | "for" | "while") => score += 1,
                    _ => {}
                },
                TokKind::Punct => {
                    let is_rust_try = tok.text == "?" && l == Lang::Rust;
                    let is_logical_and = tok.text == "&"
                        && tok.end < bytes.len()
                        && bytes[tok.end] == b'&';
                    let is_logical_or = tok.text == "|"
                        && tok.end < bytes.len()
                        && bytes[tok.end] == b'|';
                    if is_rust_try || is_logical_and || is_logical_or {
                        score += 1;
                    }
                }
                _ => {}
            }
        }
        return score;
    }

    // Fallback keyword scan for non-indexed text/code languages.
    for word in src.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if matches!(word, "if" | "elif" | "for" | "while" | "switch" | "case" | "catch") {
            score += 1;
        }
    }
    score
}

fn sanitize_confidence(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn lang_label(lang: Option<Lang>) -> &'static str {
    match lang {
        Some(Lang::Rust) => "rust",
        Some(Lang::Python) => "python",
        Some(Lang::Json) => "json",
        Some(Lang::Ll) => "ll",
        None => "text",
    }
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

fn format_line_ending(buf_eol: BufferLineEnding, indent_eol: IndentLineEnding) -> String {
    if buf_eol == BufferLineEnding::Mixed || indent_eol == IndentLineEnding::Mixed {
        return "mixed".to_string();
    }
    match indent_eol {
        IndentLineEnding::Lf => "lf".to_string(),
        IndentLineEnding::CrLf => "crlf".to_string(),
        IndentLineEnding::Cr => "cr".to_string(),
        IndentLineEnding::Mixed => "mixed".to_string(),
        IndentLineEnding::None => match buf_eol {
            BufferLineEnding::Lf => "none".to_string(),
            BufferLineEnding::Crlf => "crlf".to_string(),
            BufferLineEnding::Mixed => "mixed".to_string(),
        },
    }
}

fn format_indent_style(style: IndentStyle) -> String {
    match style {
        IndentStyle::Tabs => "tabs".to_string(),
        IndentStyle::Spaces(w) => format!("spaces:{w}"),
        IndentStyle::Mixed { tabs, spaces } => format!("mixed:{tabs}t/{spaces}s"),
    }
}

// ---------------------------------------------------------------------------
// Deterministic serialization (SARIF 2.1.0 JSON, hotspot CSV, summary JSON)
// ---------------------------------------------------------------------------

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for ch in s.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
        out
    } else {
        s.to_string()
    }
}

fn format_sarif_json(
    spec: &DevDiagnosticsSpec,
    files: &[FileDiagnosticMetrics],
    diagnostics: &[DiagnosticItem],
) -> String {
    let mut artifacts_sorted: Vec<&FileDiagnosticMetrics> = files.iter().collect();
    artifacts_sorted.sort_by(|a, b| a.path.cmp(&b.path));

    let mut out = String::new();
    out.push_str("{\"$schema\":");
    out.push_str(&json_escape(SARIF_SCHEMA_URI));
    out.push_str(",\"version\":");
    out.push_str(&json_escape(SARIF_VERSION));
    out.push_str(",\"runs\":[{\"tool\":{\"driver\":{\"name\":");
    out.push_str(&json_escape(TOOL_NAME));
    out.push_str(",\"version\":");
    out.push_str(&json_escape(TOOL_VERSION));
    out.push_str(",\"rules\":[");

    for (i, rule) in RULES.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        out.push_str(&json_escape(rule.id));
        out.push_str(",\"name\":");
        out.push_str(&json_escape(rule.name));
        out.push_str(",\"shortDescription\":{\"text\":");
        out.push_str(&json_escape(rule.short_description));
        out.push_str("},\"defaultConfiguration\":{\"level\":");
        out.push_str(&json_escape(rule.default_level.as_sarif_level()));
        out.push_str("}}");
    }

    out.push_str("]}},\"artifacts\":[");
    for (i, art) in artifacts_sorted.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"location\":{\"uri\":");
        out.push_str(&json_escape(&art.path));
        out.push_str("},\"length\":");
        out.push_str(&art.bytes.to_string());
        out.push_str(",\"hashes\":{\"sha-256\":");
        out.push_str(&json_escape(&art.sha256));
        out.push_str("}}");
    }

    out.push_str("],\"results\":[");
    for (i, d) in diagnostics.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"ruleId\":");
        out.push_str(&json_escape(&d.rule_id));
        out.push_str(",\"level\":");
        out.push_str(&json_escape(d.severity.as_sarif_level()));
        out.push_str(",\"message\":{\"text\":");
        out.push_str(&json_escape(&d.message));
        out.push_str("},\"locations\":[{\"physicalLocation\":{\"artifactLocation\":{\"uri\":");
        out.push_str(&json_escape(&d.file));
        out.push_str("},\"region\":{\"startLine\":");
        out.push_str(&d.line.to_string());
        out.push_str(",\"startColumn\":");
        out.push_str(&d.column.to_string());
        out.push_str(",\"endColumn\":");
        out.push_str(&d.end_column.to_string());
        out.push_str("}}}]}");
    }

    out.push_str("],\"properties\":{\"schema\":");
    out.push_str(&json_escape(SCHEMA_VERSION));
    out.push_str(",\"project\":");
    out.push_str(&json_escape(&spec.project_name));
    out.push_str("}}]}");
    out
}

fn format_hotspot_csv(files: &[FileDiagnosticMetrics]) -> String {
    let mut out = String::new();
    out.push_str(
        "path,language,bytes,lines,chars,utf16_units,has_bom,line_ending,indent_style,indent_confidence,sha256,symbol_defs,symbol_refs,cross_file_refs_in,cross_file_refs_out,syntax_errors,fold_ranges,complexity_score,error_count,warning_count,note_count,hotspot_score\n",
    );
    for f in files {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{:.4},{},{},{},{},{},{},{},{},{},{},{},{}\n",
            csv_escape(&f.path),
            csv_escape(&f.language),
            f.bytes,
            f.lines,
            f.chars,
            f.utf16_units,
            f.has_bom,
            csv_escape(&f.line_ending),
            csv_escape(&f.indent_style),
            f.indent_confidence,
            f.sha256,
            f.symbol_defs,
            f.symbol_refs,
            f.cross_file_refs_in,
            f.cross_file_refs_out,
            f.syntax_errors,
            f.fold_ranges,
            f.complexity_score,
            f.error_count,
            f.warning_count,
            f.note_count,
            f.hotspot_score,
        ));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn format_summary_json(
    spec: &DevDiagnosticsSpec,
    total_bytes: usize,
    total_lines: usize,
    total_symbol_defs: usize,
    total_symbol_refs: usize,
    cross_file_reference_count: usize,
    duplicate_symbols: &[DuplicateSymbolCandidate],
    unused_functions: &[UnusedSymbolCandidate],
    error_count: usize,
    warning_count: usize,
    note_count: usize,
    rule_counts: &BTreeMap<String, usize>,
    files: &[FileDiagnosticMetrics],
    sarif_sha256: &str,
    sarif_bytes: usize,
    csv_sha256: &str,
    csv_bytes: usize,
) -> String {
    let mut out = String::new();
    out.push_str("{\"schema\":");
    out.push_str(&json_escape(SCHEMA_VERSION));
    out.push_str(",\"project_name\":");
    out.push_str(&json_escape(&spec.project_name));
    out.push_str(&format!(
        ",\"file_count\":{},\"total_bytes\":{},\"total_lines\":{},\"total_symbol_defs\":{},\"total_symbol_refs\":{},\"cross_file_reference_count\":{},\"error_count\":{},\"warning_count\":{},\"note_count\":{},\"total_diagnostics\":{}",
        files.len(),
        total_bytes,
        total_lines,
        total_symbol_defs,
        total_symbol_refs,
        cross_file_reference_count,
        error_count,
        warning_count,
        note_count,
        error_count + warning_count + note_count,
    ));

    out.push_str(",\"thresholds\":{");
    out.push_str(&format!(
        "\"max_files\":{},\"max_bytes_per_source\":{},\"max_line_length\":{},\"max_complexity\":{},\"default_indent_width\":{}",
        spec.max_files,
        spec.max_bytes_per_source,
        spec.max_line_length,
        spec.max_complexity,
        spec.default_indent_width,
    ));
    out.push_str("},\"rule_counts\":{");
    for (i, (rule, count)) in rule_counts.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&json_escape(rule));
        out.push(':');
        out.push_str(&count.to_string());
    }
    out.push_str("},\"duplicate_symbols\":[");
    for (i, dup) in duplicate_symbols.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        out.push_str(&json_escape(&dup.name));
        out.push_str(",\"kind\":");
        out.push_str(&json_escape(&dup.kind));
        out.push_str(",\"locations\":[");
        for (j, loc) in dup.locations.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            out.push_str(&json_escape(loc));
        }
        out.push_str("]}");
    }
    out.push_str("],\"unused_functions\":[");
    for (i, unused) in unused_functions.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        out.push_str(&json_escape(&unused.name));
        out.push_str(",\"file\":");
        out.push_str(&json_escape(&unused.file));
        out.push_str(&format!(
            ",\"line\":{},\"scope\":{},\"reference_count\":{}}}",
            unused.line,
            json_escape(&unused.scope),
            unused.reference_count,
        ));
    }
    out.push_str("],\"artifacts\":{\"sarif\":{\"filename\":");
    out.push_str(&json_escape(SARIF_FILENAME));
    out.push_str(&format!(
        ",\"bytes\":{},\"sha256\":{}}},\"hotspots_csv\":{{\"filename\":{},\"bytes\":{},\"sha256\":{}}}}},\"files\":[",
        sarif_bytes,
        json_escape(sarif_sha256),
        json_escape(HOTSPOT_CSV_FILENAME),
        csv_bytes,
        json_escape(csv_sha256),
    ));

    for (i, f) in files.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"path\":");
        out.push_str(&json_escape(&f.path));
        out.push_str(",\"language\":");
        out.push_str(&json_escape(&f.language));
        out.push_str(&format!(
            ",\"bytes\":{},\"lines\":{},\"chars\":{},\"utf16_units\":{},\"has_bom\":{},\"line_ending\":{},\"indent_style\":{},\"indent_confidence\":{:.4},\"sha256\":{},\"symbol_defs\":{},\"symbol_refs\":{},\"cross_file_refs_in\":{},\"cross_file_refs_out\":{},\"syntax_errors\":{},\"fold_ranges\":{},\"complexity_score\":{},\"error_count\":{},\"warning_count\":{},\"note_count\":{},\"hotspot_score\":{}}}",
            f.bytes,
            f.lines,
            f.chars,
            f.utf16_units,
            f.has_bom,
            json_escape(&f.line_ending),
            json_escape(&f.indent_style),
            f.indent_confidence,
            json_escape(&f.sha256),
            f.symbol_defs,
            f.symbol_refs,
            f.cross_file_refs_in,
            f.cross_file_refs_out,
            f.syntax_errors,
            f.fold_ranges,
            f.complexity_score,
            f.error_count,
            f.warning_count,
            f.note_count,
            f.hotspot_score,
        ));
    }
    out.push_str("]}");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todo_marker_respects_word_boundaries() {
        assert_eq!(find_todo_markers("// TODO: fix this"), vec![(4, "TODO")]);
        assert_eq!(
            find_todo_markers("# FIXME and HACK and XXX"),
            vec![(3, "FIXME"), (13, "HACK"), (22, "XXX")]
        );
        assert!(find_todo_markers("let METHODOLOGY = 1;").is_empty());
        assert!(find_todo_markers("let MY_TODO_ITEM = 1;").is_empty());
    }

    #[test]
    fn trailing_whitespace_reports_unicode_column() {
        assert_eq!(trailing_whitespace_start_col("let x = 1;"), None);
        assert_eq!(trailing_whitespace_start_col("let x = 1;  "), Some(11));
        assert_eq!(trailing_whitespace_start_col("αβ\t "), Some(3));
    }

    #[test]
    fn csv_and_json_escape_special_chars() {
        assert_eq!(csv_escape("plain"), "plain");
        assert_eq!(csv_escape("a,\"b\"\nc"), "\"a,\"\"b\"\"\nc\"");
        assert_eq!(json_escape("a\"b\\c\n\t\u{01}"), "\"a\\\"b\\\\c\\n\\t\\u0001\"");
    }
}

#[cfg(test)]
mod publication_recovery_tests {
    use super::*;

    #[test]
    fn rollback_retains_the_original_beside_a_late_occupant() {
        let dir = std::env::temp_dir().join(format!(
            "forge-diagnostic-restore-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let target = dir.join("conflict");
        let sibling = dir.join("sibling");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(&target)
            .unwrap()
            .write_all(b"private old")
            .unwrap();
        options
            .open(&sibling)
            .unwrap()
            .write_all(b"sibling old")
            .unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTimesExt;
            // Give the old file a distinct creation time so NTFS tunneling can
            // make it observably different from the fresh staged file.
            fs::OpenOptions::new()
                .write(true)
                .open(&sibling)
                .unwrap()
                .set_times(fs::FileTimes::new().set_created(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000),
                ))
                .unwrap();
        }
        let perms = fs::metadata(&target).unwrap().permissions();
        let files = [
            (target.as_path(), b"new".as_slice()),
            (sibling.as_path(), b"next".as_slice()),
        ];
        let guard = commit_files_atomic(&dir, &files).unwrap();
        for swap in &guard.committed_entries {
            let (path, old) = swap.backup.as_ref().unwrap();
            assert!(same_artifact(old, &TrackedFile::from_path(path).unwrap()));
            let (_, new) = swap.installed.as_ref().unwrap();
            assert!(same_artifact(
                new,
                &TrackedFile::from_path(&swap.target).unwrap()
            ));
        }
        fs::write(&target, b"late edit").unwrap();
        let mut db = AssetDb::new();
        let asset = db.upsert(
            "test://self",
            AssetKind::Generic,
            vec![],
            Default::default(),
        );
        let source = db.add_dependency(asset, asset).unwrap_err();
        let error = guard.failed(DevDiagnosticsError::AssetDbError(source.to_string()));
        assert!(matches!(error, DevDiagnosticsError::AssetDbError(_)));
        assert!(error.to_string().contains(&target.display().to_string()));
        assert!(error.to_string().contains(&source.to_string()));
        assert_eq!(fs::read(&target).unwrap(), b"late edit");
        assert_eq!(fs::read(&sibling).unwrap(), b"sibling old");
        assert_eq!(fs::metadata(&sibling).unwrap().permissions(), perms);
        let recovery = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| fs::read(path).is_ok_and(|bytes| bytes == b"private old"))
            .expect("previous bytes must remain recoverable");
        assert_eq!(fs::metadata(&recovery).unwrap().permissions(), perms);
        assert!(error.to_string().contains(&recovery.display().to_string()));

        // A blocked post-commit cleanup must leave the published bytes in place.
        let guard = commit_files_atomic(&dir, &files).unwrap();
        let backup = &guard.committed_entries[0].backup.as_ref().unwrap().0;
        let held = dir.join("held");
        fs::rename(backup, &held).unwrap();
        fs::create_dir(backup).unwrap();
        let occupant = backup.join("unrelated");
        fs::write(&occupant, b"keep").unwrap();
        guard.finalize();
        assert_eq!(fs::read(&occupant).unwrap(), b"keep");
        assert_eq!(fs::read(&held).unwrap(), b"late edit");
        assert_eq!(fs::read(&recovery).unwrap(), b"private old");
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read(&sibling).unwrap(), b"next");
        fs::remove_dir_all(&dir).unwrap();
    }
}
