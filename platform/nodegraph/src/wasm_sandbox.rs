//! Embedded WebAssembly plugin sandbox behind the replaceable [`WasmNodeSandbox`] trait.
//!
//! Architectural choice (ADR 0005 / Section 13 Dependency Control):
//! `wasmi` (`MIT/Apache-2.0`, 8 crates in runtime tree, 0 proc-macros, 0 C build deps)
//! was selected over JIT `wasmtime` (`Apache-2.0 WITH LLVM-exception`, 100+ crates)
//! because nodegraph expressions/custom nodes execute short pure functions where
//! sub-millisecond cold instantiation, ~100 ns warm call latency, minimal binary/compile
//! footprint, and deterministic fuel + memory containment outweigh JIT throughput.

use std::fmt;

use wasmi::{
    Config, Engine, Error as WasmiError, Linker, Module, Store, StoreLimits, StoreLimitsBuilder,
    TrapCode, Val, ValType,
};

use crate::kind::{NodeError, NodeKind, ParamDesc, PortDesc};
use crate::value::{Value, ValueType};

/// Resource limits enforced on every sandboxed WASM execution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WasmLimits {
    /// Maximum fuel instructions allowed per invocation.
    pub max_fuel: u64,
    /// Maximum linear memory bytes permitted for a module instance.
    pub max_memory_bytes: usize,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self {
            max_fuel: 1_000_000,
            max_memory_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Scalar values crossing the WASM plugin ABI boundary.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WasmVal {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
}

impl WasmVal {
    fn to_wasmi(self) -> Val {
        match self {
            Self::I32(v) => Val::I32(v),
            Self::I64(v) => Val::I64(v),
            Self::F32(v) => Val::F32(v.into()),
            Self::F64(v) => Val::F64(v.into()),
        }
    }

    fn from_wasmi(val: &Val) -> Result<Self, WasmSandboxError> {
        match val {
            Val::I32(v) => Ok(Self::I32(*v)),
            Val::I64(v) => Ok(Self::I64(*v)),
            Val::F32(v) => Ok(Self::F32(f32::from(*v))),
            Val::F64(v) => Ok(Self::F64(f64::from(*v))),
            other => Err(WasmSandboxError::UnsupportedValue(format!(
                "unsupported WASM return value: {other:?}"
            ))),
        }
    }
}

/// Errors returned by [`WasmNodeSandbox`] implementations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WasmSandboxError {
    /// Module failed WASM magic/header/bytecode validation.
    InvalidModule(String),
    /// Fuel budget exhausted (e.g. infinite or runaway loop).
    OutOfFuel { fuel_limit: u64 },
    /// Linear memory load/store out of bounds.
    MemoryOutOfBounds,
    /// Other WASM runtime trap (unreachable, integer divide by zero, etc.).
    Trap(String),
    /// Requested exported function was not found.
    MissingExport(String),
    /// Export signature or input/output count/type mismatch.
    SignatureMismatch(String),
    /// Linear memory or table limit exceeded.
    MemoryLimitExceeded(String),
    /// Unsupported node `Value` or WASM `ValType` at ABI boundary.
    UnsupportedValue(String),
}

impl fmt::Display for WasmSandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidModule(msg) => write!(f, "invalid WASM module: {msg}"),
            Self::OutOfFuel { fuel_limit } => {
                write!(f, "WASM execution exhausted fuel budget ({fuel_limit})")
            }
            Self::MemoryOutOfBounds => write!(f, "WASM memory access out of bounds"),
            Self::Trap(msg) => write!(f, "WASM trap: {msg}"),
            Self::MissingExport(name) => write!(f, "missing WASM export: {name}"),
            Self::SignatureMismatch(msg) => write!(f, "WASM signature mismatch: {msg}"),
            Self::MemoryLimitExceeded(msg) => write!(f, "WASM memory limit exceeded: {msg}"),
            Self::UnsupportedValue(msg) => write!(f, "unsupported WASM value: {msg}"),
        }
    }
}

impl std::error::Error for WasmSandboxError {}

/// Replaceable execution backend for sandboxed WebAssembly plugin nodes.
pub trait WasmNodeSandbox: Send + Sync {
    /// Human-readable backend identifier (e.g. `"wasmi"`).
    fn backend_name(&self) -> &'static str;

    /// Compiles, isolates, and executes `export_name` on raw `WasmVal` arguments.
    fn call_raw(
        &self,
        module_bytes: &[u8],
        export_name: &str,
        args: &[WasmVal],
        limits: WasmLimits,
    ) -> Result<Vec<WasmVal>, WasmSandboxError>;

    /// Evaluates a nodegraph plugin function mapping `Value` inputs to `Value` outputs.
    fn eval_node(
        &self,
        module_bytes: &[u8],
        export_name: &str,
        inputs: &[Value],
        output_types: &[ValueType],
        limits: WasmLimits,
    ) -> Result<Vec<Value>, WasmSandboxError>;
}

struct StoreState {
    limits: StoreLimits,
}

/// Pre-compiled `wasmi` module handle that instantiates a fresh isolated `Store`
/// on every call, preserving deterministic execution and zero cross-call state leakage.
pub struct WasmiCompiledModule {
    engine: Engine,
    module: Module,
}

impl WasmiCompiledModule {
    /// Validates and compiles a `.wasm` binary once for repeated warm calls.
    pub fn compile(sandbox: &WasmiSandbox, module_bytes: &[u8]) -> Result<Self, WasmSandboxError> {
        let module = Module::new(&sandbox.engine, module_bytes)
            .map_err(|err| WasmSandboxError::InvalidModule(err.to_string()))?;
        Ok(Self {
            engine: sandbox.engine.clone(),
            module,
        })
    }

    /// Invokes `export_name` inside a fresh isolated `Store` bounded by `limits`.
    pub fn call_raw(
        &self,
        export_name: &str,
        args: &[WasmVal],
        limits: WasmLimits,
    ) -> Result<Vec<WasmVal>, WasmSandboxError> {
        call_module_raw(&self.engine, &self.module, export_name, args, limits)
    }

    /// Evaluates `export_name` with nodegraph [`Value`] arguments inside an isolated `Store`.
    pub fn eval_node(
        &self,
        export_name: &str,
        inputs: &[Value],
        output_types: &[ValueType],
        limits: WasmLimits,
    ) -> Result<Vec<Value>, WasmSandboxError> {
        eval_module_node(&self.engine, &self.module, export_name, inputs, output_types, limits)
    }
}

/// Bytecode-interpreted WASM sandbox powered by `wasmi` (`MIT/Apache-2.0`).
#[derive(Clone)]
pub struct WasmiSandbox {
    engine: Engine,
}

impl fmt::Debug for WasmiSandbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WasmiSandbox")
            .field("backend", &"wasmi")
            .finish()
    }
}

impl Default for WasmiSandbox {
    fn default() -> Self {
        Self::new()
    }
}

impl WasmiSandbox {
    /// Creates a fuel-metered `wasmi` engine with standard WASM validation enabled.
    pub fn new() -> Self {
        let mut config = Config::default();
        config.consume_fuel(true);
        Self {
            engine: Engine::new(&config),
        }
    }

    /// Pre-compiles `module_bytes` for repeated warm calls.
    pub fn compile(&self, module_bytes: &[u8]) -> Result<WasmiCompiledModule, WasmSandboxError> {
        WasmiCompiledModule::compile(self, module_bytes)
    }
}

impl WasmNodeSandbox for WasmiSandbox {
    fn backend_name(&self) -> &'static str {
        "wasmi"
    }

    fn call_raw(
        &self,
        module_bytes: &[u8],
        export_name: &str,
        args: &[WasmVal],
        limits: WasmLimits,
    ) -> Result<Vec<WasmVal>, WasmSandboxError> {
        let module = Module::new(&self.engine, module_bytes)
            .map_err(|err| WasmSandboxError::InvalidModule(err.to_string()))?;
        call_module_raw(&self.engine, &module, export_name, args, limits)
    }

    fn eval_node(
        &self,
        module_bytes: &[u8],
        export_name: &str,
        inputs: &[Value],
        output_types: &[ValueType],
        limits: WasmLimits,
    ) -> Result<Vec<Value>, WasmSandboxError> {
        let module = Module::new(&self.engine, module_bytes)
            .map_err(|err| WasmSandboxError::InvalidModule(err.to_string()))?;
        eval_module_node(&self.engine, &module, export_name, inputs, output_types, limits)
    }
}

fn call_module_raw(
    engine: &Engine,
    module: &Module,
    export_name: &str,
    args: &[WasmVal],
    limits: WasmLimits,
) -> Result<Vec<WasmVal>, WasmSandboxError> {
    let store_limits = StoreLimitsBuilder::new()
        .memory_size(limits.max_memory_bytes)
        .instances(1)
        .memories(1)
        .tables(1)
        .trap_on_grow_failure(true)
        .build();
    let mut store = Store::new(
        engine,
        StoreState {
            limits: store_limits,
        },
    );
    store.limiter(|state| &mut state.limits);
    store
        .set_fuel(limits.max_fuel)
        .map_err(|err| WasmSandboxError::Trap(err.to_string()))?;

    let linker: Linker<StoreState> = Linker::new(engine);
    let instance = linker
        .instantiate_and_start(&mut store, module)
        .map_err(|err| map_wasmi_error(err, limits.max_fuel))?;

    let func = instance
        .get_func(&store, export_name)
        .ok_or_else(|| WasmSandboxError::MissingExport(export_name.to_owned()))?;

    let func_ty = func.ty(&store);
    let param_tys = func_ty.params();
    if param_tys.len() != args.len() {
        return Err(WasmSandboxError::SignatureMismatch(format!(
            "expected {} arguments, got {}",
            param_tys.len(),
            args.len()
        )));
    }
    let wasmi_args: Vec<Val> = args.iter().copied().map(WasmVal::to_wasmi).collect();
    for (expected, actual) in param_tys.iter().zip(&wasmi_args) {
        if *expected != actual.ty() {
            return Err(WasmSandboxError::SignatureMismatch(format!(
                "argument type mismatch: expected {expected:?}, got {:?}",
                actual.ty()
            )));
        }
    }

    let result_tys = func_ty.results();
    let mut results: Vec<Val> = result_tys.iter().map(|ty| default_val(*ty)).collect();
    func.call(&mut store, &wasmi_args, &mut results)
        .map_err(|err| map_wasmi_error(err, limits.max_fuel))?;

    results.iter().map(WasmVal::from_wasmi).collect()
}

fn eval_module_node(
    engine: &Engine,
    module: &Module,
    export_name: &str,
    inputs: &[Value],
    output_types: &[ValueType],
    limits: WasmLimits,
) -> Result<Vec<Value>, WasmSandboxError> {
    let mut raw_args = Vec::with_capacity(inputs.len());
    for v in inputs {
        raw_args.push(value_to_wasm(v)?);
    }
    let raw_results = call_module_raw(engine, module, export_name, &raw_args, limits)?;
    if raw_results.len() != output_types.len() {
        return Err(WasmSandboxError::SignatureMismatch(format!(
            "expected {} outputs, got {}",
            output_types.len(),
            raw_results.len()
        )));
    }
    raw_results
        .iter()
        .zip(output_types)
        .map(|(raw, ty)| wasm_to_value(*raw, ty))
        .collect()
}

fn default_val(ty: ValType) -> Val {
    match ty {
        ValType::I32 => Val::I32(0),
        ValType::I64 => Val::I64(0),
        ValType::F32 => Val::F32(0.0f32.into()),
        ValType::F64 => Val::F64(0.0f64.into()),
        ValType::V128 => Val::V128(0u128.into()),
        ValType::FuncRef => Val::FuncRef(wasmi::Nullable::Null),
        ValType::ExternRef => Val::ExternRef(wasmi::Nullable::Null),
    }
}

fn value_to_wasm(val: &Value) -> Result<WasmVal, WasmSandboxError> {
    match val {
        Value::Bool(b) => Ok(WasmVal::I32(i32::from(*b))),
        Value::Int(i) => Ok(WasmVal::I64(*i)),
        Value::F64(f) => {
            if !f.is_finite() {
                return Err(WasmSandboxError::UnsupportedValue(
                    "non-finite f64 input rejected".into(),
                ));
            }
            Ok(WasmVal::F64(*f))
        }
        Value::Text(_) | Value::Image(_) => Err(WasmSandboxError::UnsupportedValue(
            "only scalar Bool/Int/F64 values are supported at scalar WASM ABI".into(),
        )),
    }
}

fn wasm_to_value(raw: WasmVal, ty: &ValueType) -> Result<Value, WasmSandboxError> {
    match (raw, ty) {
        (WasmVal::I32(i), ValueType::Bool) => Ok(Value::Bool(i != 0)),
        (WasmVal::I64(i), ValueType::Int) => Ok(Value::Int(i)),
        (WasmVal::F64(f), ValueType::F64) => {
            if !f.is_finite() {
                return Err(WasmSandboxError::Trap(
                    "WASM node produced non-finite f64 output".into(),
                ));
            }
            Ok(Value::F64(f))
        }
        _ => Err(WasmSandboxError::SignatureMismatch(format!(
            "cannot convert {raw:?} to nodegraph {ty:?}"
        ))),
    }
}

fn map_wasmi_error(err: WasmiError, fuel_limit: u64) -> WasmSandboxError {
    if let Some(trap) = err.as_trap_code() {
        return match trap {
            TrapCode::OutOfFuel => WasmSandboxError::OutOfFuel { fuel_limit },
            TrapCode::MemoryOutOfBounds => WasmSandboxError::MemoryOutOfBounds,
            TrapCode::GrowthOperationLimited => WasmSandboxError::MemoryLimitExceeded(
                "linear memory or table growth denied by resource limiter".into(),
            ),
            other => WasmSandboxError::Trap(format!("{other:?}")),
        };
    }
    let msg = err.to_string();
    if msg.contains("memory") || msg.contains("limiter") || msg.contains("resource") {
        WasmSandboxError::MemoryLimitExceeded(msg)
    } else {
        WasmSandboxError::Trap(msg)
    }
}

/// Wraps a compiled WASM plugin module as a [`NodeKind`] so it participates directly
/// in `KindRegistry`, `Graph`, and `Evaluator`.
pub struct WasmNodeKind {
    type_name: String,
    inputs: Vec<PortDesc>,
    outputs: Vec<PortDesc>,
    params: Vec<ParamDesc>,
    export_name: String,
    limits: WasmLimits,
    compiled: WasmiCompiledModule,
}

impl WasmNodeKind {
    /// Validates and compiles a WASM plugin module into a registerable `NodeKind`.
    pub fn new(
        sandbox: &WasmiSandbox,
        type_name: impl Into<String>,
        inputs: Vec<PortDesc>,
        outputs: Vec<PortDesc>,
        export_name: impl Into<String>,
        wasm_bytes: &[u8],
        limits: WasmLimits,
    ) -> Result<Self, WasmSandboxError> {
        let compiled = sandbox.compile(wasm_bytes)?;
        Ok(Self {
            type_name: type_name.into(),
            inputs,
            outputs,
            params: Vec::new(),
            export_name: export_name.into(),
            limits,
            compiled,
        })
    }
}

impl NodeKind for WasmNodeKind {
    fn type_name(&self) -> &str {
        &self.type_name
    }

    fn inputs(&self) -> &[PortDesc] {
        &self.inputs
    }

    fn outputs(&self) -> &[PortDesc] {
        &self.outputs
    }

    fn params(&self) -> &[ParamDesc] {
        &self.params
    }

    fn eval(&self, params: &[Value], inputs: &[Value]) -> Result<Vec<Value>, NodeError> {
        if !params.is_empty() {
            return Err(NodeError::Evaluation(
                "wasm plugin node expects no static parameters".into(),
            ));
        }
        if inputs.len() != self.inputs.len()
            || inputs
                .iter()
                .zip(&self.inputs)
                .any(|(v, d)| v.type_of() != d.value_type)
        {
            return Err(NodeError::Evaluation(
                "arguments do not match wasm node ports".into(),
            ));
        }
        let out_types: Vec<ValueType> = self.outputs.iter().map(|p| p.value_type.clone()).collect();
        self.compiled
            .eval_node(&self.export_name, inputs, &out_types, self.limits)
            .map_err(|err| NodeError::Evaluation(err.to_string()))
    }
}
