use debugger_profiler::{
    LlBytecodeTarget, LlInstr, LlOp, RustFunction, RustSourceTarget, RustStmt, StackProfiler,
    UnifiedDebugSession,
};

fn main() {
    let rust_fn = vec![RustFunction {
        name: "main".to_string(),
        file: "app.rs".to_string(),
        stmts: vec![
            RustStmt::Assign { line: 2, var: "a".to_string(), val: 12 },
            RustStmt::AddAssign { line: 3, var: "a".to_string(), add_var: None, imm: 8 },
            RustStmt::Return { line: 4 },
        ],
    }];
    let rust = RustSourceTarget::new("app-rust", rust_fn, "main").expect("rust");
    let ll = LlBytecodeTarget::new(
        "app-ll",
        vec![
            LlInstr { file: "app.ll".to_string(), line: 1, op: LlOp::Push(4) },
            LlInstr { file: "app.ll".to_string(), line: 2, op: LlOp::Push(9) },
            LlInstr { file: "app.ll".to_string(), line: 3, op: LlOp::Mul },
            LlInstr { file: "app.ll".to_string(), line: 4, op: LlOp::Store("z".to_string()) },
            LlInstr { file: "app.ll".to_string(), line: 5, op: LlOp::Halt },
        ],
    );

    let mut sess = UnifiedDebugSession::new(Some(rust), Some(ll));
    sess.active_target_mut().unwrap().set_breakpoint("app.rs", 4);
    sess.active_target_mut().unwrap().continue_exec();
    let rust_val = sess.active_target().unwrap().evaluate("a").unwrap();

    sess.select_target(debugger_profiler::TargetKind::Ll);
    sess.active_target_mut().unwrap().set_breakpoint("app.ll", 5);
    sess.active_target_mut().unwrap().continue_exec();
    let ll_val = sess.active_target().unwrap().evaluate("z").unwrap();

    let mut prof = StackProfiler::new();
    prof.record_sample(&["main", "rust_step"], 400);
    prof.record_sample(&["main", "ll_vm"], 600);
    let svg = prof.render_flamegraph_svg("dual-target", 640);
    println!(
        "dbg_prof_check: ok rust_a={} ll_z={} total_us={} svg_bytes={}",
        rust_val,
        ll_val,
        prof.total_us,
        svg.len()
    );
}
