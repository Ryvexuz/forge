use debugger_profiler::{
    DebugTarget, LlBytecodeTarget, LlInstr, LlOp, RustFunction, RustSourceTarget, RustStmt,
    StackProfiler, StopReason, TargetKind, UnifiedDebugSession, decode_dap_frame, encode_dap_frame,
};

fn sample_rust_target() -> RustSourceTarget {
    let funcs = vec![
        RustFunction {
            name: "main".to_string(),
            file: "src/main.rs".to_string(),
            stmts: vec![
                RustStmt::Assign { line: 2, var: "x".to_string(), val: 10 },
                RustStmt::Call { line: 3, func: "helper".to_string() },
                RustStmt::AddAssign { line: 4, var: "x".to_string(), add_var: None, imm: 5 },
                RustStmt::Return { line: 5 },
            ],
        },
        RustFunction {
            name: "helper".to_string(),
            file: "src/main.rs".to_string(),
            stmts: vec![
                RustStmt::Assign { line: 9, var: "h".to_string(), val: 42 },
                RustStmt::Return { line: 10 },
            ],
        },
    ];
    RustSourceTarget::new("rust-bin", funcs, "main").expect("valid rust entry")
}

fn sample_ll_target() -> LlBytecodeTarget {
    let code = vec![
        LlInstr { file: "kern.ll".to_string(), line: 1, op: LlOp::Push(6) },
        LlInstr { file: "kern.ll".to_string(), line: 2, op: LlOp::Push(7) },
        LlInstr { file: "kern.ll".to_string(), line: 3, op: LlOp::Call { label: "mul_acc".to_string(), target_pc: 5 } },
        LlInstr { file: "kern.ll".to_string(), line: 4, op: LlOp::Store("ans".to_string()) },
        LlInstr { file: "kern.ll".to_string(), line: 5, op: LlOp::Halt },
        // pc=5 mul_acc
        LlInstr { file: "kern.ll".to_string(), line: 10, op: LlOp::Mul },
        LlInstr { file: "kern.ll".to_string(), line: 11, op: LlOp::Ret },
    ];
    LlBytecodeTarget::new("ll-vm", code)
}

#[test]
fn dap_framing_roundtrips_cleanly() {
    let payload = r#"{"seq":1,"type":"request","command":"initialize"}"#;
    let wire = encode_dap_frame(payload);
    let (decoded, consumed) = decode_dap_frame(&wire).expect("decode valid frame");
    assert_eq!(decoded, payload);
    assert_eq!(consumed, wire.len());
}

#[test]
fn rust_target_breakpoints_step_locals_and_memory() {
    let mut rt = sample_rust_target();
    assert!(rt.set_breakpoint("src/main.rs", 9));
    let stop = rt.continue_exec();
    assert_eq!(stop, StopReason::Breakpoint);
    let frames = rt.stack_frames();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].name, "helper");
    assert_eq!(frames[1].name, "main");

    // Step line 9: h = 42
    assert_eq!(rt.step_in(), StopReason::Step);
    assert_eq!(rt.evaluate("h").as_deref(), Ok("42"));
    assert_eq!(rt.read_memory(0, 8), 42_i64.to_le_bytes());

    // Step out back into main at line 4
    assert_eq!(rt.step_out(), StopReason::Step);
    assert_eq!(rt.stack_frames().len(), 1);
    assert_eq!(rt.evaluate("x + 7").as_deref(), Ok("17"));
}

#[test]
fn ll_target_bytecode_breakpoints_calls_and_stack() {
    let mut ll = sample_ll_target();
    assert!(ll.set_breakpoint("kern.ll", 10));
    assert_eq!(ll.continue_exec(), StopReason::Breakpoint);
    assert_eq!(ll.stack_frames()[0].name, "mul_acc");
    assert_eq!(ll.step_out(), StopReason::Step);
    assert_eq!(ll.evaluate("__tos").as_deref(), Ok("42"));

    // Finish to store + halt
    assert_eq!(ll.step_in(), StopReason::Step);
    assert_eq!(ll.evaluate("ans").as_deref(), Ok("42"));
    assert_eq!(ll.continue_exec(), StopReason::Halted);
    assert!(ll.is_halted());
}

#[test]
fn unified_dap_session_switches_between_rust_and_ll() {
    let mut sess = UnifiedDebugSession::new(Some(sample_rust_target()), Some(sample_ll_target()));
    let bp_rust = encode_dap_frame(
        r#"{"seq":1,"type":"request","command":"setBreakpoints","arguments":{"file":"src/main.rs","line":3}}"#,
    );
    let resp1 = sess.handle_framed_bytes(&bp_rust).expect("bp rust");
    let (body1, _) = decode_dap_frame(&resp1).unwrap();
    assert!(body1.contains(r#""verified":true"#));

    let cont1 = encode_dap_frame(r#"{"seq":2,"type":"request","command":"continue"}"#);
    sess.handle_framed_bytes(&cont1).unwrap();
    let eval1 = encode_dap_frame(
        r#"{"seq":3,"type":"request","command":"evaluate","arguments":{"expression":"x"}}"#,
    );
    let (eval1_json, _) = decode_dap_frame(&sess.handle_framed_bytes(&eval1).unwrap()).unwrap();
    assert!(eval1_json.contains(r#""result":"10""#));

    // Switch over DAP to LL target
    let sw = encode_dap_frame(
        r#"{"seq":4,"type":"request","command":"switchTarget","arguments":{"target":"ll"}}"#,
    );
    sess.handle_framed_bytes(&sw).unwrap();
    assert_eq!(sess.active_target().unwrap().kind(), TargetKind::Ll);

    let bp_ll = encode_dap_frame(
        r#"{"seq":5,"type":"request","command":"setBreakpoints","arguments":{"file":"kern.ll","line":4}}"#,
    );
    sess.handle_framed_bytes(&bp_ll).unwrap();
    let cont_ll = encode_dap_frame(r#"{"seq":6,"type":"request","command":"continue"}"#);
    sess.handle_framed_bytes(&cont_ll).unwrap();
    let eval_ll = encode_dap_frame(
        r#"{"seq":7,"type":"request","command":"evaluate","arguments":{"expression":"__tos"}}"#,
    );
    let (eval_ll_json, _) = decode_dap_frame(&sess.handle_framed_bytes(&eval_ll).unwrap()).unwrap();
    assert!(eval_ll_json.contains(r#""result":"42""#));
}

#[test]
fn profiler_folds_stacks_and_renders_flamegraph_svg() {
    let mut prof = StackProfiler::new();
    prof.record_sample(&["main", "solve", "assemble"], 300);
    prof.record_sample(&["main", "solve", "cg_iter"], 500);
    prof.record_sample(&["main", "solve", "cg_iter"], 200);

    let totals = prof.function_totals();
    assert_eq!(totals["main"].total_us, 1000);
    assert_eq!(totals["main"].self_us, 0);
    assert_eq!(totals["cg_iter"].self_us, 700);
    assert_eq!(totals["assemble"].self_us, 300);

    let folded = prof.to_folded_text();
    assert!(folded.contains("main;solve;cg_iter 700"));

    let svg = prof.render_flamegraph_svg("forge profile", 800);
    assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
    assert!(svg.contains("<title>cg_iter (700 us)</title>"));
}
