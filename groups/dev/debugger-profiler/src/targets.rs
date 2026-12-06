//! Dual debug targets (Rust source-line stepper & LL bytecode VM) + unified DAP session.

use std::collections::{BTreeMap, BTreeSet};

use crate::dap::{DapEvent, DapRequest, DapResponse, decode_dap_frame, encode_dap_frame, escape_json, format_dap_event, format_dap_response, parse_dap_request_json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Rust,
    Ll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Entry,
    Breakpoint,
    Step,
    Halted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    pub id: usize,
    pub name: String,
    pub file: String,
    pub line: usize,
}

pub trait DebugTarget {
    fn kind(&self) -> TargetKind;
    fn target_name(&self) -> &str;
    fn set_breakpoint(&mut self, file: &str, line: usize) -> bool;
    fn clear_breakpoints(&mut self);
    fn continue_exec(&mut self) -> StopReason;
    fn step_in(&mut self) -> StopReason;
    fn step_over(&mut self) -> StopReason;
    fn step_out(&mut self) -> StopReason;
    fn stack_frames(&self) -> Vec<StackFrame>;
    fn locals(&self, frame_id: usize) -> Vec<(String, String)>;
    fn evaluate(&self, expr: &str) -> Result<String, String>;
    fn read_memory(&self, addr: usize, len: usize) -> Vec<u8>;
    fn is_halted(&self) -> bool;
}

/// Rust statement-level execution model representing debuggable source functions and statements.
#[derive(Debug, Clone)]
pub enum RustStmt {
    Assign { line: usize, var: String, val: i64 },
    AddAssign { line: usize, var: String, add_var: Option<String>, imm: i64 },
    Call { line: usize, func: String },
    Return { line: usize },
}

#[derive(Debug, Clone)]
pub struct RustFunction {
    pub name: String,
    pub file: String,
    pub stmts: Vec<RustStmt>,
}

#[derive(Debug, Clone)]
struct RustFrameState {
    func_idx: usize,
    pc: usize,
    locals: BTreeMap<String, i64>,
}

pub struct RustSourceTarget {
    name: String,
    funcs: Vec<RustFunction>,
    frames: Vec<RustFrameState>,
    breakpoints: BTreeSet<(String, usize)>,
    memory: Vec<u8>,
    halted: bool,
}

impl RustSourceTarget {
    pub fn new(name: impl Into<String>, funcs: Vec<RustFunction>, entry: &str) -> Result<Self, String> {
        let entry_idx = funcs
            .iter()
            .position(|f| f.name == entry)
            .ok_or_else(|| format!("entry Rust function '{entry}' not found"))?;
        Ok(Self {
            name: name.into(),
            funcs,
            frames: vec![RustFrameState {
                func_idx: entry_idx,
                pc: 0,
                locals: BTreeMap::new(),
            }],
            breakpoints: BTreeSet::new(),
            memory: vec![0_u8; 256],
            halted: false,
        })
    }

    fn current_loc(&self) -> Option<(String, usize)> {
        let top = self.frames.last()?;
        let f = &self.funcs[top.func_idx];
        let stmt = f.stmts.get(top.pc)?;
        let line = match stmt {
            RustStmt::Assign { line, .. }
            | RustStmt::AddAssign { line, .. }
            | RustStmt::Call { line, .. }
            | RustStmt::Return { line } => *line,
        };
        Some((f.file.clone(), line))
    }

    fn step_one_stmt(&mut self) -> bool {
        if self.halted {
            return false;
        }
        let Some(top) = self.frames.last_mut() else {
            self.halted = true;
            return false;
        };
        let f_idx = top.func_idx;
        let pc = top.pc;
        let Some(stmt) = self.funcs[f_idx].stmts.get(pc).cloned() else {
            self.frames.pop();
            if self.frames.is_empty() {
                self.halted = true;
            }
            return !self.halted;
        };

        match stmt {
            RustStmt::Assign { var, val, .. } => {
                if let Some(t) = self.frames.last_mut() {
                    t.locals.insert(var, val);
                    t.pc += 1;
                }
                let bytes = val.to_le_bytes();
                self.memory[..8].copy_from_slice(&bytes);
            }
            RustStmt::AddAssign { var, add_var, imm, .. } => {
                if let Some(t) = self.frames.last_mut() {
                    let rhs = add_var
                        .as_ref()
                        .and_then(|k| t.locals.get(k).copied())
                        .unwrap_or(0)
                        + imm;
                    let cur = t.locals.get(&var).copied().unwrap_or(0);
                    let next_v = cur + rhs;
                    t.locals.insert(var, next_v);
                    t.pc += 1;
                    let bytes = next_v.to_le_bytes();
                    self.memory[8..16].copy_from_slice(&bytes);
                }
            }
            RustStmt::Call { func, .. } => {
                if let Some(t) = self.frames.last_mut() {
                    t.pc += 1;
                }
                if let Some(callee) = self.funcs.iter().position(|f| f.name == func) {
                    self.frames.push(RustFrameState {
                        func_idx: callee,
                        pc: 0,
                        locals: BTreeMap::new(),
                    });
                }
            }
            RustStmt::Return { .. } => {
                self.frames.pop();
                if self.frames.is_empty() {
                    self.halted = true;
                }
            }
        }
        !self.halted
    }
}

impl DebugTarget for RustSourceTarget {
    fn kind(&self) -> TargetKind {
        TargetKind::Rust
    }

    fn target_name(&self) -> &str {
        &self.name
    }

    fn set_breakpoint(&mut self, file: &str, line: usize) -> bool {
        let exists = self.funcs.iter().any(|f| f.file == file);
        if exists {
            self.breakpoints.insert((file.to_string(), line));
        }
        exists
    }

    fn clear_breakpoints(&mut self) {
        self.breakpoints.clear();
    }

    fn continue_exec(&mut self) -> StopReason {
        for _ in 0..10_000 {
            if !self.step_one_stmt() {
                return StopReason::Halted;
            }
            if let Some(loc) = self.current_loc()
                && self.breakpoints.contains(&loc)
            {
                return StopReason::Breakpoint;
            }
        }
        StopReason::Halted
    }

    fn step_in(&mut self) -> StopReason {
        if self.step_one_stmt() {
            StopReason::Step
        } else {
            StopReason::Halted
        }
    }

    fn step_over(&mut self) -> StopReason {
        let start_depth = self.frames.len();
        if !self.step_one_stmt() {
            return StopReason::Halted;
        }
        for _ in 0..10_000 {
            if self.halted {
                return StopReason::Halted;
            }
            if let Some(loc) = self.current_loc()
                && self.breakpoints.contains(&loc)
            {
                return StopReason::Breakpoint;
            }
            if self.frames.len() <= start_depth {
                return StopReason::Step;
            }
            if !self.step_one_stmt() {
                return StopReason::Halted;
            }
        }
        StopReason::Halted
    }

    fn step_out(&mut self) -> StopReason {
        let start_depth = self.frames.len();
        for _ in 0..10_000 {
            if !self.step_one_stmt() {
                return StopReason::Halted;
            }
            if self.frames.len() < start_depth {
                return StopReason::Step;
            }
            if let Some(loc) = self.current_loc()
                && self.breakpoints.contains(&loc)
            {
                return StopReason::Breakpoint;
            }
        }
        StopReason::Halted
    }

    fn stack_frames(&self) -> Vec<StackFrame> {
        self.frames
            .iter()
            .enumerate()
            .rev()
            .map(|(id, st)| {
                let f = &self.funcs[st.func_idx];
                let line = f
                    .stmts
                    .get(st.pc)
                    .map(|s| match s {
                        RustStmt::Assign { line, .. }
                        | RustStmt::AddAssign { line, .. }
                        | RustStmt::Call { line, .. }
                        | RustStmt::Return { line } => *line,
                    })
                    .unwrap_or(0);
                StackFrame {
                    id,
                    name: f.name.clone(),
                    file: f.file.clone(),
                    line,
                }
            })
            .collect()
    }

    fn locals(&self, frame_id: usize) -> Vec<(String, String)> {
        self.frames
            .get(frame_id)
            .map(|f| {
                f.locals
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn evaluate(&self, expr: &str) -> Result<String, String> {
        let trimmed = expr.trim();
        let top = self.frames.last().ok_or("no active stack frame")?;
        if let Some((lhs, rhs)) = trimmed.split_once('+') {
            let lval = resolve_rust_atom(&top.locals, lhs.trim())?;
            let rval = resolve_rust_atom(&top.locals, rhs.trim())?;
            return Ok((lval + rval).to_string());
        }
        resolve_rust_atom(&top.locals, trimmed).map(|v| v.to_string())
    }

    fn read_memory(&self, addr: usize, len: usize) -> Vec<u8> {
        let end = addr.saturating_add(len).min(self.memory.len());
        if addr >= end {
            Vec::new()
        } else {
            self.memory[addr..end].to_vec()
        }
    }

    fn is_halted(&self) -> bool {
        self.halted
    }
}

fn resolve_rust_atom(locals: &BTreeMap<String, i64>, tok: &str) -> Result<i64, String> {
    if let Ok(n) = tok.parse::<i64>() {
        return Ok(n);
    }
    locals
        .get(tok)
        .copied()
        .ok_or_else(|| format!("unknown identifier '{tok}'"))
}

/// Low-level LL stack-bytecode instruction with source line metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlInstr {
    pub file: String,
    pub line: usize,
    pub op: LlOp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlOp {
    Push(i64),
    Load(String),
    Store(String),
    Add,
    Sub,
    Mul,
    Call { label: String, target_pc: usize },
    Ret,
    Halt,
}

#[derive(Debug, Clone)]
struct LlFrame {
    name: String,
    return_pc: usize,
    locals: BTreeMap<String, i64>,
}

pub struct LlBytecodeTarget {
    name: String,
    code: Vec<LlInstr>,
    pc: usize,
    stack: Vec<i64>,
    frames: Vec<LlFrame>,
    breakpoints: BTreeSet<(String, usize)>,
    memory: Vec<u8>,
    halted: bool,
}

impl LlBytecodeTarget {
    pub fn new(name: impl Into<String>, code: Vec<LlInstr>) -> Self {
        Self {
            name: name.into(),
            code,
            pc: 0,
            stack: Vec::new(),
            frames: vec![LlFrame {
                name: "_start".to_string(),
                return_pc: 0,
                locals: BTreeMap::new(),
            }],
            breakpoints: BTreeSet::new(),
            memory: vec![0_u8; 256],
            halted: false,
        }
    }

    fn step_one_op(&mut self) -> bool {
        if self.halted {
            return false;
        }
        let Some(instr) = self.code.get(self.pc).cloned() else {
            self.halted = true;
            return false;
        };
        match instr.op {
            LlOp::Push(v) => {
                self.stack.push(v);
                self.pc += 1;
            }
            LlOp::Load(var) => {
                let v = self
                    .frames
                    .last()
                    .and_then(|f| f.locals.get(&var).copied())
                    .unwrap_or(0);
                self.stack.push(v);
                self.pc += 1;
            }
            LlOp::Store(var) => {
                let v = self.stack.pop().unwrap_or(0);
                if let Some(f) = self.frames.last_mut() {
                    f.locals.insert(var, v);
                }
                self.memory[..8].copy_from_slice(&v.to_le_bytes());
                self.pc += 1;
            }
            LlOp::Add => {
                let b = self.stack.pop().unwrap_or(0);
                let a = self.stack.pop().unwrap_or(0);
                self.stack.push(a + b);
                self.pc += 1;
            }
            LlOp::Sub => {
                let b = self.stack.pop().unwrap_or(0);
                let a = self.stack.pop().unwrap_or(0);
                self.stack.push(a - b);
                self.pc += 1;
            }
            LlOp::Mul => {
                let b = self.stack.pop().unwrap_or(0);
                let a = self.stack.pop().unwrap_or(0);
                self.stack.push(a * b);
                self.pc += 1;
            }
            LlOp::Call { label, target_pc } => {
                let ret_pc = self.pc + 1;
                self.frames.push(LlFrame {
                    name: label,
                    return_pc: ret_pc,
                    locals: BTreeMap::new(),
                });
                self.pc = target_pc;
            }
            LlOp::Ret => {
                let popped = self.frames.pop();
                if self.frames.is_empty() {
                    self.halted = true;
                } else if let Some(frame) = popped {
                    self.pc = frame.return_pc;
                }
            }
            LlOp::Halt => {
                self.halted = true;
            }
        }
        !self.halted
    }
}

impl DebugTarget for LlBytecodeTarget {
    fn kind(&self) -> TargetKind {
        TargetKind::Ll
    }

    fn target_name(&self) -> &str {
        &self.name
    }

    fn set_breakpoint(&mut self, file: &str, line: usize) -> bool {
        let exists = self.code.iter().any(|i| i.file == file && i.line == line);
        if exists {
            self.breakpoints.insert((file.to_string(), line));
        }
        exists
    }

    fn clear_breakpoints(&mut self) {
        self.breakpoints.clear();
    }

    fn continue_exec(&mut self) -> StopReason {
        for _ in 0..10_000 {
            if !self.step_one_op() {
                return StopReason::Halted;
            }
            if let Some(instr) = self.code.get(self.pc)
                && self.breakpoints.contains(&(instr.file.clone(), instr.line))
            {
                return StopReason::Breakpoint;
            }
        }
        StopReason::Halted
    }

    fn step_in(&mut self) -> StopReason {
        if self.step_one_op() {
            StopReason::Step
        } else {
            StopReason::Halted
        }
    }

    fn step_over(&mut self) -> StopReason {
        let start_depth = self.frames.len();
        if !self.step_one_op() {
            return StopReason::Halted;
        }
        for _ in 0..10_000 {
            if self.halted {
                return StopReason::Halted;
            }
            if let Some(instr) = self.code.get(self.pc)
                && self.breakpoints.contains(&(instr.file.clone(), instr.line))
            {
                return StopReason::Breakpoint;
            }
            if self.frames.len() <= start_depth {
                return StopReason::Step;
            }
            if !self.step_one_op() {
                return StopReason::Halted;
            }
        }
        StopReason::Halted
    }

    fn step_out(&mut self) -> StopReason {
        let start_depth = self.frames.len();
        for _ in 0..10_000 {
            if !self.step_one_op() {
                return StopReason::Halted;
            }
            if self.frames.len() < start_depth {
                return StopReason::Step;
            }
            if let Some(instr) = self.code.get(self.pc)
                && self.breakpoints.contains(&(instr.file.clone(), instr.line))
            {
                return StopReason::Breakpoint;
            }
        }
        StopReason::Halted
    }

    fn stack_frames(&self) -> Vec<StackFrame> {
        let cur_loc = self
            .code
            .get(self.pc)
            .map(|i| (i.file.clone(), i.line))
            .unwrap_or_else(|| ("<eof>".to_string(), 0));
        self.frames
            .iter()
            .enumerate()
            .rev()
            .map(|(id, f)| {
                let (file, line) = if id + 1 == self.frames.len() {
                    cur_loc.clone()
                } else {
                    self.code
                        .get(f.return_pc.saturating_sub(1))
                        .map(|i| (i.file.clone(), i.line))
                        .unwrap_or_else(|| cur_loc.clone())
                };
                StackFrame {
                    id,
                    name: f.name.clone(),
                    file,
                    line,
                }
            })
            .collect()
    }

    fn locals(&self, frame_id: usize) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .frames
            .get(frame_id)
            .map(|f| {
                f.locals
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        if frame_id + 1 == self.frames.len() {
            out.push(("__tos".to_string(), self.stack.last().copied().unwrap_or(0).to_string()));
        }
        out
    }

    fn evaluate(&self, expr: &str) -> Result<String, String> {
        let trimmed = expr.trim();
        if trimmed == "__tos" {
            return Ok(self.stack.last().copied().unwrap_or(0).to_string());
        }
        let top = self.frames.last().ok_or("no active LL frame")?;
        if let Some((l, r)) = trimmed.split_once('+') {
            let lv = resolve_rust_atom(&top.locals, l.trim())?;
            let rv = resolve_rust_atom(&top.locals, r.trim())?;
            return Ok((lv + rv).to_string());
        }
        resolve_rust_atom(&top.locals, trimmed).map(|v| v.to_string())
    }

    fn read_memory(&self, addr: usize, len: usize) -> Vec<u8> {
        let end = addr.saturating_add(len).min(self.memory.len());
        if addr >= end {
            Vec::new()
        } else {
            self.memory[addr..end].to_vec()
        }
    }

    fn is_halted(&self) -> bool {
        self.halted
    }
}

/// Multi-target DAP session routing Content-Length frames across Rust and LL targets.
pub struct UnifiedDebugSession {
    rust_target: Option<RustSourceTarget>,
    ll_target: Option<LlBytecodeTarget>,
    active: TargetKind,
    next_seq: u64,
}

impl UnifiedDebugSession {
    pub fn new(rust_target: Option<RustSourceTarget>, ll_target: Option<LlBytecodeTarget>) -> Self {
        let active = if rust_target.is_some() {
            TargetKind::Rust
        } else {
            TargetKind::Ll
        };
        Self {
            rust_target,
            ll_target,
            active,
            next_seq: 1,
        }
    }

    pub fn select_target(&mut self, kind: TargetKind) -> bool {
        match kind {
            TargetKind::Rust if self.rust_target.is_some() => {
                self.active = TargetKind::Rust;
                true
            }
            TargetKind::Ll if self.ll_target.is_some() => {
                self.active = TargetKind::Ll;
                true
            }
            _ => false,
        }
    }

    pub fn active_target_mut(&mut self) -> Option<&mut dyn DebugTarget> {
        match self.active {
            TargetKind::Rust => self.rust_target.as_mut().map(|t| t as &mut dyn DebugTarget),
            TargetKind::Ll => self.ll_target.as_mut().map(|t| t as &mut dyn DebugTarget),
        }
    }

    pub fn active_target(&self) -> Option<&dyn DebugTarget> {
        match self.active {
            TargetKind::Rust => self.rust_target.as_ref().map(|t| t as &dyn DebugTarget),
            TargetKind::Ll => self.ll_target.as_ref().map(|t| t as &dyn DebugTarget),
        }
    }

    pub fn handle_framed_bytes(&mut self, frame: &[u8]) -> Result<Vec<u8>, String> {
        let (payload, _) = decode_dap_frame(frame)?;
        let req = parse_dap_request_json(&payload)?;
        let (resp, ev) = self.dispatch(req);
        let mut out = encode_dap_frame(&format_dap_response(&resp));
        if let Some(event) = ev {
            out.extend_from_slice(&encode_dap_frame(&format_dap_event(&event)));
        }
        Ok(out)
    }

    fn alloc_seq(&mut self) -> u64 {
        let s = self.next_seq;
        self.next_seq += 1;
        s
    }

    pub fn dispatch(&mut self, req: DapRequest) -> (DapResponse, Option<DapEvent>) {
        let arg = |k: &str| {
            req.args
                .iter()
                .find(|(ak, _)| ak == k)
                .map(|(_, v)| v.as_str())
        };
        let mut success = true;
        let mut message = None;
        let mut event = None;

        let body = match req.command.as_str() {
            "initialize" => r#"{"supportsConfigurationDoneRequest":true,"supportsEvaluateForHovers":true}"#.to_string(),
            "switchTarget" => {
                let ok = match arg("target") {
                    Some("rust") => self.select_target(TargetKind::Rust),
                    Some("ll") => self.select_target(TargetKind::Ll),
                    _ => false,
                };
                if !ok {
                    success = false;
                    message = Some("target not loaded".to_string());
                }
                format!(r#"{{"target":"{}"}}"#, arg("target").unwrap_or(""))
            }
            "setBreakpoints" => {
                let file = arg("file").unwrap_or("").to_string();
                let line: usize = arg("line").and_then(|s| s.parse().ok()).unwrap_or(0);
                let verified = self
                    .active_target_mut()
                    .map(|t| t.set_breakpoint(&file, line))
                    .unwrap_or(false);
                format!(r#"{{"breakpoints":[{{"verified":{verified},"line":{line}}}]}}"#)
            }
            "continue" | "next" | "stepIn" | "stepOut" => {
                let cmd = req.command.as_str();
                let stop = self.active_target_mut().map(|t| match cmd {
                    "continue" => t.continue_exec(),
                    "next" => t.step_over(),
                    "stepIn" => t.step_in(),
                    _ => t.step_out(),
                });
                match stop {
                    Some(reason) => {
                        let ev_name = if reason == StopReason::Halted {
                            "terminated"
                        } else {
                            "stopped"
                        };
                        let r_str = match reason {
                            StopReason::Breakpoint => "breakpoint",
                            StopReason::Step => "step",
                            StopReason::Entry => "entry",
                            StopReason::Halted => "terminated",
                        };
                        let ev_seq = self.alloc_seq();
                        event = Some(DapEvent {
                            seq: ev_seq,
                            event: ev_name.to_string(),
                            body: format!(r#"{{"reason":"{r_str}","threadId":1}}"#),
                        });
                        format!(r#"{{"reason":"{r_str}"}}"#)
                    }
                    None => {
                        success = false;
                        message = Some("no active target".to_string());
                        "{}".to_string()
                    }
                }
            }
            "stackTrace" => {
                let frames = self
                    .active_target()
                    .map(|t| t.stack_frames())
                    .unwrap_or_default();
                let list: Vec<String> = frames
                    .iter()
                    .map(|f| {
                        format!(
                            r#"{{"id":{},"name":"{}","file":"{}","line":{}}}"#,
                            f.id,
                            escape_json(&f.name),
                            escape_json(&f.file),
                            f.line
                        )
                    })
                    .collect();
                format!(r#"{{"stackFrames":[{}]}}"#, list.join(","))
            }
            "evaluate" => {
                let expr = arg("expression").unwrap_or("");
                match self.active_target().map(|t| t.evaluate(expr)) {
                    Some(Ok(val)) => format!(r#"{{"result":"{}"}}"#, escape_json(&val)),
                    Some(Err(e)) => {
                        success = false;
                        message = Some(e);
                        "{}".to_string()
                    }
                    None => {
                        success = false;
                        message = Some("no active target".to_string());
                        "{}".to_string()
                    }
                }
            }
            _ => "{}".to_string(),
        };

        let resp_seq = self.alloc_seq();
        let resp = DapResponse {
            seq: resp_seq,
            request_seq: req.seq,
            success,
            command: req.command,
            body,
            message,
        };
        (resp, event)
    }
}
