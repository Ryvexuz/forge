//! `ModelSession`: named parts, kernel tags, units, revision counter and the eval lifecycle.
//!
//! Eval lifecycle: parse everything (parse errors change nothing) -> clone the state as the
//! candidate -> run statements in order -> invariant gate on every part the request changed ->
//! strict mode: any error or gate finding discards the candidate (`rolled_back: true`);
//! non-strict: commit and report findings as warnings -> compact spatial diff.

use std::collections::BTreeMap;
use std::rc::Rc;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;

use crate::diff::{self, DiffInput};
use crate::dsl;
use crate::error::{ErrorCode, ModelError};
use crate::eval::{Evaluator, Value};
use crate::kernel::{Body, BrepBackend, KernelTag, Summary};
use crate::tx::{TxLog, TxOp};

/// Session length unit for bare numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LengthUnit {
    #[default]
    Mm,
    Cm,
    M,
    In,
}

impl LengthUnit {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "mm" => Some(Self::Mm),
            "cm" => Some(Self::Cm),
            "m" => Some(Self::M),
            "in" => Some(Self::In),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mm => "mm",
            Self::Cm => "cm",
            Self::M => "m",
            Self::In => "in",
        }
    }

    pub fn scale_mm(self) -> f64 {
        match self {
            Self::Mm => 1.0,
            Self::Cm => 10.0,
            Self::M => 1000.0,
            Self::In => 25.4,
        }
    }
}

/// A named part.
#[derive(Debug, Clone)]
pub struct Part {
    pub body: Body,
    pub summary: Summary,
    /// Export label set with `name(part, "label")`.
    pub label: Option<String>,
    /// Operation lineage (bounded).
    pub features: Vec<String>,
    /// Feature provenance and construction recipe (selectors, mirror).
    pub prov: crate::prov::Prov,
    /// Process-unique id of this part revision (keys the features cache).
    pub uid: u64,
}

static NEXT_UID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A fresh part-revision id.
pub fn next_part_uid() -> u64 {
    NEXT_UID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Feature reports kept per session (part revisions, most recent last).
pub const FEATURE_CACHE_SIZE: usize = 16;

/// One committed eval in the DSL log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub rev: u64,
    pub source: String,
}

/// Everything a snapshot restores.
#[derive(Debug, Clone, Default)]
pub struct State {
    pub parts: BTreeMap<String, Part>,
    pub vars: BTreeMap<String, Value>,
    pub units: LengthUnit,
    pub kernel: KernelTag,
    pub log: Vec<LogEntry>,
}

/// Maximum DSL log entries kept per session state.
pub const MAX_LOG_ENTRIES: usize = 256;

/// Session configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionConfig {
    pub brep_backend: BrepBackend,
    pub max_undo: usize,
    pub max_checkpoints: usize,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            brep_backend: BrepBackend::Auto,
            max_undo: 64,
            max_checkpoints: 16,
        }
    }
}

/// Options for [`ModelSession::eval`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvalOptions {
    /// Strict (default): roll back on any error or gate finding.
    pub strict: bool,
    /// Adds per-part detail (backend, area, triangles, features) to the diff.
    pub full: bool,
    /// Refuse the call when the session revision differs (staleness check).
    pub expected_rev: Option<u64>,
    /// Treat `INTERFERING` part pairs that involve a changed part as invariant-gate findings.
    pub check_interference: bool,
}

impl Default for EvalOptions {
    fn default() -> Self {
        Self {
            strict: true,
            full: false,
            expected_rev: None,
            check_interference: false,
        }
    }
}

/// The modeling session facade.
#[derive(Debug, Clone)]
pub struct ModelSession {
    state: State,
    rev: u64,
    tx: TxLog,
    config: SessionConfig,
    /// `inspect features` reports keyed by part revision uid.
    feature_cache: std::cell::RefCell<Vec<(u64, JsonValue)>>,
}

impl Default for ModelSession {
    fn default() -> Self {
        Self::new(SessionConfig::default())
    }
}

fn same_body(a: &Body, b: &Body) -> bool {
    match (a, b) {
        (Body::Occt(x), Body::Occt(y)) => Rc::ptr_eq(x, y),
        (Body::Faceted(x), Body::Faceted(y)) | (Body::Mesh(x), Body::Mesh(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

impl ModelSession {
    pub fn new(config: SessionConfig) -> Self {
        Self {
            state: State::default(),
            rev: 0,
            tx: TxLog::new(config.max_undo, config.max_checkpoints),
            config,
            feature_cache: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// Cached features report for a part revision, computing it with `make` on a miss.
    pub fn cached_features(
        &self,
        uid: u64,
        make: impl FnOnce() -> Result<JsonValue, ModelError>,
    ) -> Result<(JsonValue, bool), ModelError> {
        if let Some((_, v)) = self.feature_cache.borrow().iter().find(|(u, _)| *u == uid) {
            return Ok((v.clone(), true));
        }
        let v = make()?;
        let mut c = self.feature_cache.borrow_mut();
        if c.len() >= FEATURE_CACHE_SIZE {
            c.remove(0);
        }
        c.push((uid, v.clone()));
        Ok((v, false))
    }

    pub fn config(&self) -> SessionConfig {
        self.config
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn part(&self, name: &str) -> Option<&Part> {
        self.state.parts.get(name)
    }

    pub fn part_names(&self) -> Vec<String> {
        self.state.parts.keys().cloned().collect()
    }

    pub fn undo_depth(&self) -> usize {
        self.tx.undo_depth()
    }

    pub fn redo_depth(&self) -> usize {
        self.tx.redo_depth()
    }

    fn check_rev(&self, expected: Option<u64>) -> Result<(), ModelError> {
        match expected {
            Some(e) if e != self.rev => Err(ModelError::stale_rev(e, self.rev)),
            _ => Ok(()),
        }
    }

    /// Runs DSL `code` transactionally and returns the compact spatial diff.
    ///
    /// On error the session is unchanged; render the error with [`ModelError::to_json`].
    pub fn eval(&mut self, code: &str, opts: &EvalOptions) -> Result<JsonValue, ModelError> {
        self.check_rev(opts.expected_rev)?;
        let stmts = dsl::parse(code)?;
        let mut candidate = self.state.clone();
        let mut warn = Vec::new();
        let (touched, removed, added, origin) = {
            let mut ev = Evaluator::new(&mut candidate, self.config.brep_backend);
            for (i, stmt) in stmts.iter().enumerate() {
                if let Err(e) = ev.exec(i + 1, stmt) {
                    if opts.strict {
                        return Err(e);
                    }
                    warn.push(format!("skipped from statement {}: {e}", i + 1));
                    break;
                }
            }
            (ev.touched, ev.removed, ev.added, ev.origin)
        };
        // Invariant gate on every part changed by this request.
        let mut first_fail: Option<ModelError> = None;
        for name in &touched {
            let Some(part) = candidate.parts.get(name) else {
                continue;
            };
            let findings = part.summary.gate_findings();
            if findings.is_empty() {
                continue;
            }
            let tagged: Vec<String> = findings.iter().map(|f| format!("{name}: {f}")).collect();
            if opts.strict {
                let (stmt, pos) = origin.get(name).copied().unwrap_or_default();
                let mut e = ModelError::new(
                    ErrorCode::GateFailed,
                    format!("`{name}` failed the invariant gate"),
                )
                .with_hint("adjust the last operation on this part; dimensions or overlaps may be degenerate")
                .at(pos)
                .in_stmt(stmt);
                if first_fail.is_none() {
                    e.gate = tagged;
                    first_fail = Some(e);
                } else if let Some(f) = first_fail.as_mut() {
                    f.gate.extend(tagged);
                }
            } else {
                warn.extend(tagged);
            }
        }
        if let Some(e) = first_fail {
            return Err(e);
        }
        if opts.check_interference && candidate.parts.len() > 1 {
            let clashes = interference_findings(&candidate, &touched)?;
            if !clashes.is_empty() {
                if opts.strict {
                    let name = clashes[0].0.clone();
                    let (stmt, pos) = origin.get(&name).copied().unwrap_or_default();
                    let mut e = ModelError::new(
                        ErrorCode::GateFailed,
                        format!("`{name}` interferes with another part"),
                    )
                    .with_hint("move the parts apart (inspect what=contacts lists every pair)")
                    .at(pos)
                    .in_stmt(stmt);
                    e.gate = clashes.into_iter().map(|(_, f)| f).collect();
                    return Err(e);
                }
                warn.extend(clashes.into_iter().map(|(_, f)| f));
            }
        }
        // Commit.
        let pre = std::mem::replace(&mut self.state, candidate);
        self.rev += 1;
        self.state.log.push(LogEntry {
            rev: self.rev,
            source: code.to_string(),
        });
        if self.state.log.len() > MAX_LOG_ENTRIES {
            self.state.log.remove(0);
        }
        let removed: Vec<String> = removed
            .into_iter()
            .filter(|n| pre.parts.contains_key(n))
            .collect();
        let out = diff::build(&DiffInput {
            rev: self.rev,
            pre: &pre,
            post: &self.state,
            changed: &touched,
            removed: &removed,
            added: &added,
            warn: &warn,
            full: opts.full,
        });
        self.tx.record(pre);
        Ok(out)
    }

    /// Restores `next` as the current state; returns the diff and the replaced state.
    fn switch_to(&mut self, next: State, op: TxOp) -> (JsonValue, State) {
        let pre = std::mem::replace(&mut self.state, next);
        self.rev += 1;
        let mut changed = Vec::new();
        for (name, part) in &self.state.parts {
            match pre.parts.get(name) {
                Some(old) if same_body(&old.body, &part.body) => {}
                _ => changed.push(name.clone()),
            }
        }
        let removed: Vec<String> = pre
            .parts
            .keys()
            .filter(|n| !self.state.parts.contains_key(*n))
            .cloned()
            .collect();
        let mut out = diff::build(&DiffInput {
            rev: self.rev,
            pre: &pre,
            post: &self.state,
            changed: &changed,
            removed: &removed,
            added: &BTreeMap::new(),
            warn: &[],
            full: false,
        });
        if let JsonValue::Object(m) = &mut out {
            m.insert("op".into(), JsonValue::String(op.as_str().into()));
            m.insert("undo".into(), JsonValue::Int(self.tx.undo_depth() as i64));
            m.insert("redo".into(), JsonValue::Int(self.tx.redo_depth() as i64));
            m.insert("checkpoints".into(), str_list(&self.tx.checkpoint_names()));
        }
        (out, pre)
    }

    /// Runs a transaction operation.
    pub fn tx(
        &mut self,
        op: TxOp,
        name: Option<&str>,
        expected_rev: Option<u64>,
    ) -> Result<JsonValue, ModelError> {
        if op.mutates() {
            self.check_rev(expected_rev)?;
        }
        match op {
            TxOp::Status => Ok(self.status_json()),
            TxOp::Checkpoint => {
                let n = match name {
                    Some(n) => {
                        if !crate::eval::valid_label(n) {
                            return Err(ModelError::new(
                                ErrorCode::BadArgument,
                                format!("checkpoint name `{n}` is invalid"),
                            )
                            .with_hint("use 1-64 characters from [A-Za-z0-9_-]"));
                        }
                        n.to_string()
                    }
                    None => format!("cp{}", self.rev),
                };
                self.tx.checkpoint(n.clone(), self.state.clone());
                let mut s = self.status_json();
                if let JsonValue::Object(m) = &mut s {
                    m.insert("op".into(), JsonValue::String("checkpoint".into()));
                    m.insert("name".into(), JsonValue::String(n));
                }
                Ok(s)
            }
            TxOp::Rollback => {
                let target = self.tx.checkpoint_state(name)?;
                let (out, pre) = self.switch_to(target, op);
                self.tx.record(pre);
                Ok(self.refresh_depths(out))
            }
            TxOp::Reset => {
                let (out, pre) = self.switch_to(State::default(), op);
                self.tx.record(pre);
                Ok(self.refresh_depths(out))
            }
            TxOp::Undo => {
                let prev = self.tx.undo(self.state.clone())?;
                let (out, _) = self.switch_to(prev, op);
                Ok(self.refresh_depths(out))
            }
            TxOp::Redo => {
                let next = self.tx.redo(self.state.clone())?;
                let (out, _) = self.switch_to(next, op);
                Ok(self.refresh_depths(out))
            }
        }
    }

    fn refresh_depths(&self, mut out: JsonValue) -> JsonValue {
        if let JsonValue::Object(m) = &mut out {
            m.insert("undo".into(), JsonValue::Int(self.tx.undo_depth() as i64));
            m.insert("redo".into(), JsonValue::Int(self.tx.redo_depth() as i64));
        }
        out
    }

    /// `{ rev, op:"status", undo, redo, checkpoints, parts, units, kernel }`.
    pub fn status_json(&self) -> JsonValue {
        json_obj(vec![
            ("rev", JsonValue::Int(self.rev as i64)),
            ("op", JsonValue::String("status".into())),
            ("undo", JsonValue::Int(self.tx.undo_depth() as i64)),
            ("redo", JsonValue::Int(self.tx.redo_depth() as i64)),
            ("checkpoints", str_list(&self.tx.checkpoint_names())),
            ("parts", str_list(&self.part_names())),
            ("units", JsonValue::String(self.state.units.as_str().into())),
            (
                "kernel",
                JsonValue::String(self.state.kernel.as_str().into()),
            ),
        ])
    }
}

/// `(changed part, finding)` for every interfering pair that involves a part in `touched`.
fn interference_findings(
    state: &State,
    touched: &[String],
) -> Result<Vec<(String, String)>, ModelError> {
    let pairs = crate::contacts::classify(
        &state.parts,
        &[],
        None,
        &crate::contacts::ContactOptions::default(),
    )?;
    Ok(pairs
        .into_iter()
        .filter(|p| p.kind == crate::contacts::ContactKind::Interfering)
        .filter_map(|p| {
            let changed = if touched.contains(&p.a) {
                p.a.clone()
            } else if touched.contains(&p.b) {
                p.b.clone()
            } else {
                return None;
            };
            let vol = p
                .volume_mm3
                .map(|v| format!(" ({v:.1} mm3)"))
                .unwrap_or_default();
            Some((changed, format!("{}/{}: interfering{vol}", p.a, p.b)))
        })
        .collect())
}

pub(crate) fn str_list(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}
