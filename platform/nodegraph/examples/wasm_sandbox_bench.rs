use nodegraph::wasm_sandbox::{
    WasmLimits, WasmNodeSandbox, WasmSandboxError, WasmVal, WasmiSandbox,
};
use std::hint::black_box;
use std::time::Instant;
use wasm_encoder::{
    CodeSection, ExportKind, ExportSection, Function, FunctionSection, Instruction, MemArg,
    MemorySection, MemoryType, Module, TypeSection, ValType,
};

fn build_pure_add_wasm() -> Vec<u8> {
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
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::F64Add);
    f.instruction(&Instruction::End);
    codes.function(&f);
    module.section(&codes);
    module.finish()
}

fn build_loop_wasm() -> Vec<u8> {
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

fn build_oob_wasm() -> Vec<u8> {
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
    exports.export("oob", ExportKind::Func, 0);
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

fn main() {
    let add_wasm = build_pure_add_wasm();
    let loop_wasm = build_loop_wasm();
    let oob_wasm = build_oob_wasm();
    let limits = WasmLimits {
        max_fuel: 1_000,
        max_memory_bytes: 2 * 65536,
    };

    let sandbox = WasmiSandbox::new();

    let t_cold = Instant::now();
    let cold_res = sandbox
        .call_raw(&add_wasm, "eval", &[WasmVal::F64(2.5), WasmVal::F64(3.5)], limits)
        .unwrap();
    let cold_us = t_cold.elapsed().as_secs_f64() * 1e6;
    assert_eq!(cold_res, vec![WasmVal::F64(6.0)]);

    let compiled = sandbox.compile(&add_wasm).unwrap();
    let iters = 2_000;
    let t_warm = Instant::now();
    for _ in 0..iters {
        let r = compiled
            .call_raw("eval", &[WasmVal::F64(1.25), WasmVal::F64(2.75)], limits)
            .unwrap();
        black_box(r);
    }
    let warm_us = t_warm.elapsed().as_secs_f64() * 1e6 / iters as f64;

    let loop_err = sandbox.call_raw(&loop_wasm, "spin", &[], limits).unwrap_err();
    let oob_err = sandbox.call_raw(&oob_wasm, "oob", &[], limits).unwrap_err();
    let bad_err = sandbox.call_raw(b"badmagic", "eval", &[], limits).unwrap_err();
    assert_eq!(loop_err, WasmSandboxError::OutOfFuel { fuel_limit: 1_000 });
    assert_eq!(oob_err, WasmSandboxError::MemoryOutOfBounds);
    assert!(matches!(bad_err, WasmSandboxError::InvalidModule(_)));

    println!(
        "wasm_sandbox_bench backend={} cold_compile_inst_call={cold_us:.1} us warm_isolated_inst_call={warm_us:.2} us loop_trap={loop_err:?} oob_trap={oob_err:?}",
        sandbox.backend_name()
    );
}
