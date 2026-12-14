use nodegraph::eval::Evaluator;
use nodegraph::graph::{Graph, Position};
use nodegraph::kind::{KindRegistry, PortDesc};
use nodegraph::value::{Value, ValueType};
use nodegraph::wasm_sandbox::{
    WasmLimits, WasmNodeKind, WasmNodeSandbox, WasmSandboxError, WasmVal, WasmiSandbox,
};
use wasm_encoder::{
    CodeSection, ExportKind, ExportSection, Function, FunctionSection, GlobalSection, GlobalType,
    EntityType, ImportSection, Instruction, MemArg, MemorySection, MemoryType, Module, TypeSection,
    ValType,
};

fn build_linear_comb_wasm() -> Vec<u8> {
    // fn eval(a: f64, b: f64) -> f64 { a * 2.0 + b }
    let mut module = Module::new();
    let mut types = TypeSection::new();
    types.ty().function([ValType::F64, ValType::F64], [ValType::F64]);
    module.section(&types);

    let mut funcs = FunctionSection::new();
    funcs.function(0);
    module.section(&funcs);

    let mut exports = ExportSection::new();
    exports.export("eval", ExportKind::Func, 0);
    module.section(&exports);

    let mut codes = CodeSection::new();
    let mut f = Function::new([]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::F64Const(2.0.into()));
    f.instruction(&Instruction::F64Mul);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::F64Add);
    f.instruction(&Instruction::End);
    codes.function(&f);
    module.section(&codes);
    module.finish()
}

fn build_stateful_counter_wasm() -> Vec<u8> {
    // Global $g = 10; Memory[0] = 0; fn next() -> i64 { $g += 1; mem[0] += 1; $g + mem[0] }
    let mut module = Module::new();
    let mut types = TypeSection::new();
    types.ty().function([], [ValType::I64]);
    module.section(&types);

    let mut funcs = FunctionSection::new();
    funcs.function(0);
    module.section(&funcs);

    let mut mems = MemorySection::new();
    mems.memory(MemoryType {
        minimum: 1,
        maximum: Some(1),
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    module.section(&mems);

    let mut globals = GlobalSection::new();
    globals.global(
        GlobalType {
            val_type: ValType::I64,
            mutable: true,
            shared: false,
        },
        &wasm_encoder::ConstExpr::i64_const(10),
    );
    module.section(&globals);

    let mut exports = ExportSection::new();
    exports.export("next", ExportKind::Func, 0);
    module.section(&exports);

    let mut codes = CodeSection::new();
    let mut f = Function::new([]);
    // $g = $g + 1
    f.instruction(&Instruction::GlobalGet(0));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::GlobalSet(0));
    // mem[0] = mem[0] + 1
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I64Load(MemArg {
        offset: 0,
        align: 3,
        memory_index: 0,
    }));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::I64Store(MemArg {
        offset: 0,
        align: 3,
        memory_index: 0,
    }));
    // return $g + mem[0] -> always 11 + 1 = 12 if isolated per call
    f.instruction(&Instruction::GlobalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I64Load(MemArg {
        offset: 0,
        align: 3,
        memory_index: 0,
    }));
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::End);
    codes.function(&f);
    module.section(&codes);
    module.finish()
}

fn build_infinite_loop_wasm() -> Vec<u8> {
    let mut module = Module::new();
    let mut types = TypeSection::new();
    types.ty().function([], [ValType::I32]);
    module.section(&types);
    let mut funcs = FunctionSection::new();
    funcs.function(0);
    module.section(&funcs);
    let mut exports = ExportSection::new();
    exports.export("spin", ExportKind::Func, 0);
    module.section(&exports);
    let mut codes = CodeSection::new();
    let mut f = Function::new([]);
    f.instruction(&Instruction::Loop(wasm_encoder::BlockType::Empty));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::End);
    codes.function(&f);
    module.section(&codes);
    module.finish()
}

fn build_oob_load_wasm() -> Vec<u8> {
    let mut module = Module::new();
    let mut types = TypeSection::new();
    types.ty().function([], [ValType::I32]);
    module.section(&types);
    let mut funcs = FunctionSection::new();
    funcs.function(0);
    module.section(&funcs);
    let mut mems = MemorySection::new();
    mems.memory(MemoryType {
        minimum: 1,
        maximum: Some(1),
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    module.section(&mems);
    let mut exports = ExportSection::new();
    exports.export("oob_load", ExportKind::Func, 0);
    module.section(&exports);
    let mut codes = CodeSection::new();
    let mut f = Function::new([]);
    f.instruction(&Instruction::I32Const(65536));
    f.instruction(&Instruction::I32Load(MemArg {
        offset: 0,
        align: 2,
        memory_index: 0,
    }));
    f.instruction(&Instruction::End);
    codes.function(&f);
    module.section(&codes);
    module.finish()
}

fn build_oob_store_wasm() -> Vec<u8> {
    let mut module = Module::new();
    let mut types = TypeSection::new();
    types.ty().function([], []);
    module.section(&types);
    let mut funcs = FunctionSection::new();
    funcs.function(0);
    module.section(&funcs);
    let mut mems = MemorySection::new();
    mems.memory(MemoryType {
        minimum: 1,
        maximum: Some(1),
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    module.section(&mems);
    let mut exports = ExportSection::new();
    exports.export("oob_store", ExportKind::Func, 0);
    module.section(&exports);
    let mut codes = CodeSection::new();
    let mut f = Function::new([]);
    f.instruction(&Instruction::I32Const(65536));
    f.instruction(&Instruction::I32Const(42));
    f.instruction(&Instruction::I32Store(MemArg {
        offset: 0,
        align: 2,
        memory_index: 0,
    }));
    f.instruction(&Instruction::End);
    codes.function(&f);
    module.section(&codes);
    module.finish()
}

fn build_mem_grow_wasm() -> Vec<u8> {
    let mut module = Module::new();
    let mut types = TypeSection::new();
    types.ty().function([], [ValType::I32]);
    module.section(&types);
    let mut funcs = FunctionSection::new();
    funcs.function(0);
    module.section(&funcs);
    let mut mems = MemorySection::new();
    mems.memory(MemoryType {
        minimum: 1,
        maximum: Some(256),
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    module.section(&mems);
    let mut exports = ExportSection::new();
    exports.export("grow", ExportKind::Func, 0);
    module.section(&exports);
    let mut codes = CodeSection::new();
    let mut f = Function::new([]);
    f.instruction(&Instruction::I32Const(64));
    f.instruction(&Instruction::MemoryGrow(0));
    f.instruction(&Instruction::End);
    codes.function(&f);
    module.section(&codes);
    module.finish()
}

#[test]
fn host_edit_import_is_unavailable_and_growth_respects_exact_byte_limit() {
    let sandbox = WasmiSandbox::new();
    let mut module = Module::new();
    let mut types = TypeSection::new();
    types.ty().function([], []);
    module.section(&types);
    let mut imports = ImportSection::new();
    imports.import("studio", "edit", EntityType::Function(0));
    module.section(&imports);
    let mut exports = ExportSection::new();
    exports.export("edit", ExportKind::Func, 0);
    module.section(&exports);
    let err = sandbox.call_raw(&module.finish(), "edit", &[], WasmLimits::default()).unwrap_err();
    assert!(
        matches!(&err, WasmSandboxError::Trap(msg) if msg.contains("studio") && msg.contains("edit")),
        "expected unresolved host import, got {err:?}"
    );

    // The module starts at one page and asks for another 64.
    let grow = build_mem_grow_wasm();
    let mut limits = WasmLimits { max_memory_bytes: 65 * 65536, ..WasmLimits::default() };
    assert_eq!(sandbox.call_raw(&grow, "grow", &[], limits).unwrap(), [WasmVal::I32(1)]);
    limits.max_memory_bytes -= 1;
    assert!(matches!(
        sandbox.call_raw(&grow, "grow", &[], limits),
        Err(WasmSandboxError::MemoryLimitExceeded(_))
    ));
}

#[test]
fn wasm_node_kind_evaluates_deterministically_in_nodegraph() {
    let sandbox = WasmiSandbox::new();
    assert_eq!(sandbox.backend_name(), "wasmi");

    let wasm_bytes = build_linear_comb_wasm();
    let plugin_kind = WasmNodeKind::new(
        &sandbox,
        "plugin.linear_comb",
        vec![
            PortDesc {
                name: "a".into(),
                value_type: ValueType::F64,
            },
            PortDesc {
                name: "b".into(),
                value_type: ValueType::F64,
            },
        ],
        vec![PortDesc {
            name: "out".into(),
            value_type: ValueType::F64,
        }],
        "eval",
        &wasm_bytes,
        WasmLimits::default(),
    )
    .expect("valid wasm plugin");

    let mut registry = KindRegistry::new();
    nodegraph::kinds::register_all(&mut registry).unwrap();
    registry.add(Box::new(plugin_kind)).unwrap();

    let mut graph = Graph::new();
    let pos = Position { x: 0.0, y: 0.0 };
    let c1 = graph
        .add_node(&registry, "math.constant", vec![Value::F64(3.5)], pos)
        .unwrap();
    let c2 = graph
        .add_node(&registry, "math.constant", vec![Value::F64(1.25)], pos)
        .unwrap();
    let plugin = graph
        .add_node(&registry, "plugin.linear_comb", vec![], pos)
        .unwrap();
    graph.connect(c1, "out", plugin, "a").unwrap();
    graph.connect(c2, "out", plugin, "b").unwrap();

    let mut eval = Evaluator::new();
    let result = eval.evaluate(&graph, &registry, (plugin, "out")).unwrap();
    assert_eq!(result, Value::F64(8.25));
}

#[test]
fn wasm_sandbox_enforces_fresh_memory_isolation_per_call() {
    let sandbox = WasmiSandbox::new();
    let stateful_wasm = build_stateful_counter_wasm();
    let limits = WasmLimits::default();

    for _ in 0..5 {
        let out = sandbox
            .eval_node(&stateful_wasm, "next", &[], &[ValueType::Int], limits)
            .expect("isolated call must succeed");
        assert_eq!(out, vec![Value::Int(12)]);
    }
}

#[test]
fn adversarial_wasm_traps_fuel_oob_and_malformed_magic() {
    let sandbox = WasmiSandbox::new();
    let limits = WasmLimits {
        max_fuel: 1_000,
        max_memory_bytes: 2 * 65536,
    };

    // 1. Infinite loop must terminate cleanly with OutOfFuel
    let loop_wasm = build_infinite_loop_wasm();
    let err = sandbox
        .call_raw(&loop_wasm, "spin", &[], limits)
        .unwrap_err();
    assert_eq!(err, WasmSandboxError::OutOfFuel { fuel_limit: 1_000 });

    // 2. OOB linear-memory load must trap cleanly with MemoryOutOfBounds
    let oob_load = build_oob_load_wasm();
    let err = sandbox
        .call_raw(&oob_load, "oob_load", &[], limits)
        .unwrap_err();
    assert_eq!(err, WasmSandboxError::MemoryOutOfBounds);

    // 3. OOB linear-memory store must trap cleanly with MemoryOutOfBounds
    let oob_store = build_oob_store_wasm();
    let err = sandbox
        .call_raw(&oob_store, "oob_store", &[], limits)
        .unwrap_err();
    assert_eq!(err, WasmSandboxError::MemoryOutOfBounds);

    // 4. Excessive memory.grow must be denied by ResourceLimiter
    let grow_wasm = build_mem_grow_wasm();
    let grow_err = sandbox
        .call_raw(&grow_wasm, "grow", &[], limits)
        .unwrap_err();
    assert!(
        matches!(grow_err, WasmSandboxError::MemoryLimitExceeded(_)),
        "expected MemoryLimitExceeded, got {grow_err:?}"
    );

    // 5. Malformed / truncated .wasm magic rejected cleanly
    for bad in [
        &[][..],
        b"not_wasm_magic",
        &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00],
        &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0xff, 0x7f],
    ] {
        let err = sandbox.call_raw(bad, "eval", &[], limits).unwrap_err();
        assert!(
            matches!(err, WasmSandboxError::InvalidModule(_)),
            "expected InvalidModule for {bad:?}, got {err:?}"
        );
    }

    // 6. Missing export & signature mismatch
    let valid = build_linear_comb_wasm();
    assert!(matches!(
        sandbox.call_raw(&valid, "missing", &[], limits),
        Err(WasmSandboxError::MissingExport(_))
    ));
    assert!(matches!(
        sandbox.call_raw(&valid, "eval", &[WasmVal::I32(1)], limits),
        Err(WasmSandboxError::SignatureMismatch(_))
    ));
}

#[test]
fn adversarial_wasm_rejects_nonfinite_inputs_and_outputs() {
    let sandbox = WasmiSandbox::new();
    let limits = WasmLimits::default();
    let valid = build_linear_comb_wasm();

    for bad_in in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let err = sandbox
            .eval_node(
                &valid,
                "eval",
                &[Value::F64(bad_in), Value::F64(1.0)],
                &[ValueType::F64],
                limits,
            )
            .unwrap_err();
        assert!(
            matches!(err, WasmSandboxError::UnsupportedValue(_)),
            "expected UnsupportedValue for non-finite input {bad_in}, got {err:?}"
        );
    }

    // Division by zero in f64 (0.0 / 0.0 -> NaN, 1.0 / 0.0 -> +Inf) inside WASM must be rejected on output.
    let mut div_mod = Module::new();
    let mut types = TypeSection::new();
    types.ty().function([ValType::F64, ValType::F64], [ValType::F64]);
    div_mod.section(&types);
    let mut funcs = FunctionSection::new();
    funcs.function(0);
    div_mod.section(&funcs);
    let mut exports = ExportSection::new();
    exports.export("div", ExportKind::Func, 0);
    div_mod.section(&exports);
    let mut codes = CodeSection::new();
    let mut f = Function::new([]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::F64Div);
    f.instruction(&Instruction::End);
    codes.function(&f);
    div_mod.section(&codes);
    let div_bytes = div_mod.finish();

    for (num, den) in [(0.0, 0.0), (1.0, 0.0), (-1.0, 0.0)] {
        let err = sandbox
            .eval_node(
                &div_bytes,
                "div",
                &[Value::F64(num), Value::F64(den)],
                &[ValueType::F64],
                limits,
            )
            .unwrap_err();
        assert!(
            matches!(err, WasmSandboxError::Trap(_)),
            "expected Trap for non-finite output ({num}/{den}), got {err:?}"
        );
    }
}
