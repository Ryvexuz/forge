//! Regression tests for the PR #148 cross-model review blockers.

mod common;

use agent_api::mcp::json_obj;
use agent_api::{JsonValue, parse_json};
use agent_model::mcp::{MAX_LINE_BYTES, tools_list};
use agent_model::{BrepBackend, ErrorCode, EvalOptions, ModelSession};
use common::{Client, get, s, scratch, session, text};

fn eval(sess: &mut ModelSession, code: &str) -> Result<JsonValue, agent_model::ModelError> {
    sess.eval(code, &EvalOptions::default())
}

fn rpc_code(reply: &str) -> i64 {
    let v = parse_json(reply).expect("reply is JSON");
    get(&v, &["error", "code"]).as_i64().expect("error code")
}

// 1. `eval.out` is declared as an array of {part, format, name?}.
#[test]
fn eval_out_schema_is_an_array_of_export_objects() {
    let list = tools_list();
    let tools = get(&list, &["tools"]).as_array().unwrap();
    let eval_tool = tools
        .iter()
        .find(|t| get(t, &["name"]).as_str() == Some("eval"))
        .unwrap();
    let out = get(eval_tool, &["inputSchema", "properties", "out"]);
    assert_eq!(get(out, &["type"]).as_str(), Some("array"));
    let items = get(out, &["items"]);
    assert_eq!(get(items, &["type"]).as_str(), Some("object"));
    for k in ["part", "format", "name"] {
        get(items, &["properties", k]);
    }
    let required: Vec<&str> = get(items, &["required"])
        .as_array()
        .unwrap()
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert_eq!(required, ["part", "format"]);
}

// 2. Bounded stdio framing: oversized lines and non-UTF-8 get errors, the loop keeps serving.
#[test]
fn serve_bounds_lines_and_rejects_non_utf8() {
    let mut input = Vec::new();
    input.extend(std::iter::repeat_n(b'a', MAX_LINE_BYTES + 10));
    input.push(b'\n');
    input.extend_from_slice(
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"x\":\"\xff\xfe\"}\n",
    );
    input.extend_from_slice(b"\n");
    input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n");
    // An oversized final line without a newline still gets a reply.
    input.extend(std::iter::repeat_n(b'b', MAX_LINE_BYTES + 1));

    let mut server = agent_model::McpServer::new(
        session(BrepBackend::Faceted),
        agent_model::ServerConfig::default(),
    );
    let mut output = Vec::new();
    server.serve(&input[..], &mut output).unwrap();
    let out = String::from_utf8(output).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 4, "{out}");
    assert_eq!(rpc_code(lines[0]), agent_api::mcp::INVALID_REQUEST);
    assert_eq!(rpc_code(lines[1]), agent_api::mcp::PARSE_ERROR);
    let ok = parse_json(lines[2]).unwrap();
    assert_eq!(get(&ok, &["id"]).as_i64(), Some(2));
    assert!(ok.get("result").is_some(), "{}", lines[2]);
    assert_eq!(rpc_code(lines[3]), agent_api::mcp::INVALID_REQUEST);
}

// 3. Requests must carry `"jsonrpc": "2.0"`.
#[test]
fn requests_without_jsonrpc_2_are_invalid() {
    let mut c = Client::ready(BrepBackend::Faceted, None);
    for line in [
        r#"{"id":7,"method":"ping"}"#,
        r#"{"jsonrpc":"1.0","id":7,"method":"ping"}"#,
        r#"{"jsonrpc":2.0,"id":7,"method":"ping"}"#,
    ] {
        let reply = c.server.handle_line(line).expect("reply");
        assert_eq!(rpc_code(&reply), agent_api::mcp::INVALID_REQUEST, "{line}");
        let v = parse_json(&reply).unwrap();
        assert_eq!(get(&v, &["id"]).as_i64(), Some(7));
    }
    let reply = c
        .server
        .handle_line(r#"{"jsonrpc":"2.0","id":8,"method":"ping"}"#)
        .unwrap();
    assert!(parse_json(&reply).unwrap().get("result").is_some());
}

// 4a. A bad export stem is refused before the eval commits.
#[test]
fn fused_export_with_bad_name_refuses_before_commit() {
    let out = scratch("fused-name");
    let mut c = Client::ready(BrepBackend::Faceted, Some(out));
    let (v, is_error) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("p = box(5, 5, 5)")),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![
                    ("part", s("p")),
                    ("format", s("stl")),
                    ("name", s("../escape")),
                ])]),
            ),
        ]),
    );
    assert!(is_error, "{}", text(&v));
    assert_eq!(get(&v, &["code"]).as_str(), Some("path_rejected"));
    assert_eq!(c.server.session().rev(), 0, "eval must not commit");
}

// 4b. A failed export after commit sets isError but keeps the committed diff.
#[test]
fn fused_export_failure_sets_is_error_and_keeps_diff() {
    let out = scratch("fused-fail");
    let mut c = Client::ready(BrepBackend::Faceted, Some(out));
    let (v, is_error) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("p = box(5, 5, 5)")),
            (
                "out",
                JsonValue::Array(vec![
                    json_obj(vec![("part", s("p")), ("format", s("stl"))]),
                    json_obj(vec![("part", s("missing")), ("format", s("stl"))]),
                ]),
            ),
        ]),
    );
    assert!(is_error, "a failed export must set isError: {}", text(&v));
    assert_eq!(c.server.session().rev(), 1, "eval stays committed");
    assert_eq!(get(&v, &["rev"]).as_i64(), Some(1));
    get(&v, &["p", "bbox_mm"]);
    let exports = get(&v, &["exports"]).as_array().unwrap();
    assert_eq!(exports.len(), 2);
    assert!(exports[0].get("path").is_some(), "{}", text(&exports[0]));
    assert_eq!(get(&exports[1], &["ok"]), &JsonValue::Bool(false));

    // All exports succeeding is not an error.
    let (v, is_error) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("q = box(1, 2, 3)")),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![("part", s("q")), ("format", s("stl"))])]),
            ),
        ]),
    );
    assert!(!is_error, "{}", text(&v));
}

// 5. Keys `tx` writes beside part entries cannot be part names.
#[test]
fn tx_diff_keys_are_reserved() {
    let mut sess = session(BrepBackend::Faceted);
    for name in ["op", "undo", "redo", "checkpoints"] {
        let e = eval(&mut sess, &format!("{name} = box(1, 1, 1)")).unwrap_err();
        assert_eq!(e.code, ErrorCode::BadArgument, "{name}");
        assert!(e.message.contains("reserved"), "{name}: {}", e.message);
    }
}

// 7. Long `|`, `+` and `*` chains are depth-capped in the parser instead of overflowing the
// stack in evaluation or drop.
#[test]
fn long_operator_chains_are_rejected_not_stack_overflowed() {
    let max = agent_model::dsl::lexer::MAX_SOURCE_BYTES;
    let mut sess = session(BrepBackend::Faceted);
    for (head, link) in [
        ("b = 1", "+1"),
        ("b = 1", "*1"),
        ("b = 1", "-1"),
        ("a = box(1, 1, 1)\nc = a", "|to_mesh"),
    ] {
        // Tens of thousands of links, all within the source-size limit.
        let n = (max - head.len()) / link.len();
        let code = format!("{head}{}", link.repeat(n));
        assert!(code.len() <= max);
        let e = eval(&mut sess, &code).unwrap_err();
        assert_eq!(e.code, ErrorCode::ParseError, "{link}");
        assert!(e.message.contains("too deeply"), "{link}: {}", e.message);
    }
    assert_eq!(sess.rev(), 0);
}

#[test]
fn realistic_chains_within_the_cap_still_evaluate() {
    let max = agent_model::dsl::parser::MAX_DEPTH;
    let mut sess = session(BrepBackend::Faceted);
    // The deepest accepted chains evaluate (and drop) on a default test-thread stack.
    // A `+` chain may use every level below the statement; a pipe chain one fewer, because
    // the arguments of its last call sit one level deeper.
    let pipes = max - 2;
    let code = format!(
        "a = box(1, 1, 1)\nb = a{}\nn = 1{}",
        " | move(1, 0, 0)".repeat(pipes),
        " + 1".repeat(max - 1)
    );
    eval(&mut sess, &code).unwrap();
    let p = sess.part("b").unwrap();
    assert!((p.summary.bbox_min[0] - pipes as f64).abs() < 1e-9);
    // One more link is over the cap.
    let code = format!("n = 1{}", " + 1".repeat(max));
    assert!(
        eval(&mut sess, &code)
            .unwrap_err()
            .message
            .contains("too deeply")
    );
}

// 8. Value amplification through repeated list references is bounded.
#[test]
fn list_amplification_is_bounded() {
    let mut sess = session(BrepBackend::Faceted);
    let mut code = String::from("a0 = [1, 1, 1, 1, 1, 1, 1, 1]\n");
    for i in 1..12 {
        let prev = format!("a{}", i - 1);
        code.push_str(&format!("a{i} = [{}]\n", vec![prev; 8].join(", ")));
    }
    let e = eval(&mut sess, &code).unwrap_err();
    assert_eq!(e.code, ErrorCode::BadArgument);
    assert!(e.message.contains("elements"), "{}", e.message);
    assert_eq!(sess.rev(), 0);

    // Many copies of a value under the per-value cap exhaust the per-request budget.
    let mut code = format!("big = [{}]\n", vec!["1"; 4000].join(","));
    code.push_str(&format!("w = [{}]\n", vec!["big"; 15].join(",")));
    for i in 0..30 {
        code.push_str(&format!("c{i} = w\n"));
    }
    let e = eval(&mut sess, &code).unwrap_err();
    assert!(
        e.message.contains("request builds more than"),
        "{}",
        e.message
    );

    // Nesting depth is capped too.
    let mut code = String::from("n = [1]\n");
    for _ in 0..40 {
        code.push_str("n = [n]\n");
    }
    let e = eval(&mut sess, &code).unwrap_err();
    assert!(e.message.contains("nest"), "{}", e.message);
}

// 6 and 9. Unit conversions that overflow are rejected instead of producing inf.
#[test]
fn overflowing_literals_are_rejected() {
    let mut sess = session(BrepBackend::Faceted);
    for code in [
        "p = box(1, 1, 1) | rotate(z, 1e308rad)",
        "x = 1e308cm",
        "x = 1e306m",
        "x = 1e307in",
    ] {
        let e = eval(&mut sess, code).unwrap_err();
        assert_eq!(e.code, ErrorCode::BadArgument, "{code}");
        assert!(e.message.contains("out of range"), "{code}: {}", e.message);
    }
    assert_eq!(sess.rev(), 0);
}

// 10. A huge but finite axis component normalizes instead of overflowing to a zero axis.
#[test]
fn huge_axis_components_normalize() {
    let mut sess = session(BrepBackend::Faceted);
    eval(&mut sess, "r = box(10, 20, 30) | rotate((1e200, 0, 0), 90)").unwrap();
    // Diagonal huge axis: sum of squares would overflow without pre-scaling.
    eval(
        &mut sess,
        "d = box(1, 1, 1) | rotate((1e200, 1e200, 1e200), 120)",
    )
    .unwrap();
    let e = eval(&mut sess, "z = box(1, 1, 1) | rotate((1e-200, 0, 0), 90)").unwrap_err();
    assert!(e.message.contains("zero length"), "{}", e.message);
    let r = sess.part("r").unwrap();
    let size: Vec<f64> = (0..3)
        .map(|i| r.summary.bbox_max[i] - r.summary.bbox_min[i])
        .collect();
    assert!((size[0] - 10.0).abs() < 1e-6, "{size:?}");
    assert!((size[1] - 30.0).abs() < 1e-6, "{size:?}");
    assert!((size[2] - 20.0).abs() < 1e-6, "{size:?}");
}

#[test]
fn tools_list_stays_within_token_budget() {
    let t = agent_model::diff::estimate_tokens(&agent_model::diff::to_text(&tools_list()));
    eprintln!("tools/list ~{t} tokens");
    assert!(t <= 900, "tools/list ~{t} tokens");
}
