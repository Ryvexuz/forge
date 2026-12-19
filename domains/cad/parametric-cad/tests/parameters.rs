mod support;

use std::collections::BTreeMap;
use std::f64::consts::{PI, SQRT_2};

use parametric_cad::history::{
    Command, CommandHistory, apply_command_to_document, get_dimension_value,
    unapply_command_from_document,
};
use parametric_cad::model::{ExtrudeSpec, FeatureId, FeatureKind, FeatureNode};
use parametric_cad::parameters::{
    Expr, MAX_EXPR_DEPTH, MAX_INPUT_BYTES, MAX_PARAMETERS, ParamDef, ParameterBinding,
    ParameterTable, apply_parameters, compile_bindings, parse_expr,
};
use parametric_cad::settings::ParametricError;
use parametric_cad::transaction::PartSession;
use support::{build_mixed_commands, doc_from_features, load_config, rect_sketch_node};

fn eval_expr_str(src: &str) -> Result<f64, ParametricError> {
    parse_expr(src)?.evaluate(&BTreeMap::new())
}

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected {expected}, got {actual} (diff={})",
        (actual - expected).abs()
    );
}

fn prism_features(w: f64, d: f64, h: f64) -> Vec<FeatureNode> {
    vec![
        rect_sketch_node(1, w, d),
        FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: h,
                height_dim_name: Some("h".into()),
                direction_sign: 1,
            }),
        },
    ]
}

fn mixed_analytic_params(r2: f64, boss_w: f64, boss_d: f64, boss_h: f64) -> (f64, f64) {
    let (r1, h1, h2) = (30.0, 10.0, 12.0);
    let (r, c) = (2.0, 1.5);
    let vol = PI * r1 * r1 * h1 + PI * r2 * r2 * h2 + boss_w * boss_d * boss_h
        - (1.0 - PI / 4.0) * r * r * boss_h
        - 0.5 * c * c * boss_h;
    let area = 2.0 * PI * r1 * r1
        + 2.0 * PI * r1 * h1
        + 2.0 * PI * r2 * h2
        + 2.0 * (boss_w + boss_d) * boss_h
        + (PI / 2.0 - 2.0) * r * boss_h
        + (SQRT_2 - 2.0) * c * boss_h;
    (vol, area)
}

// ---------------------------------------------------------------------------
// 1. Operator precedence, associativity, unary minus, parentheses, functions
// ---------------------------------------------------------------------------

#[test]
fn expr_precedence_associativity_unary_and_parens() {
    // Standard precedence: + - < * / < unary - < ^
    assert_eq!(eval_expr_str("1 + 2 * 3").unwrap(), 7.0);
    assert_eq!(eval_expr_str("2 * 3 + 4 * 5").unwrap(), 26.0);
    assert_eq!(eval_expr_str("10 - 6 / 2").unwrap(), 7.0);
    assert_eq!(eval_expr_str("2 * 3 ^ 2").unwrap(), 18.0);
    assert_eq!(eval_expr_str("18 / 3 ^ 2").unwrap(), 2.0);

    // Left-associativity for + - * /
    assert_eq!(eval_expr_str("10 - 3 - 2").unwrap(), 5.0);
    assert_eq!(eval_expr_str("10 - 3 + 2").unwrap(), 9.0);
    assert_eq!(eval_expr_str("24 / 6 / 2").unwrap(), 2.0);
    assert_eq!(eval_expr_str("24 / 6 * 2").unwrap(), 8.0);

    // Right-associativity for ^
    assert_eq!(eval_expr_str("2^3^2").unwrap(), 512.0);
    assert_eq!(eval_expr_str("2^2^3").unwrap(), 256.0);
    assert_eq!(eval_expr_str("4^3^2").unwrap(), 262_144.0);

    // Parentheses override precedence and associativity
    assert_eq!(eval_expr_str("(1 + 2) * 3").unwrap(), 9.0);
    assert_eq!(eval_expr_str("(2^3)^2").unwrap(), 64.0);
    assert_eq!(eval_expr_str("((1 + 2) * (3 + 4)) ^ 2").unwrap(), 441.0);
    assert_eq!(eval_expr_str("10 - (3 - 2)").unwrap(), 9.0);

    // Unary minus semantics with power and binary ops
    assert_eq!(eval_expr_str("-5").unwrap(), -5.0);
    assert_eq!(eval_expr_str("--5").unwrap(), 5.0);
    assert_eq!(eval_expr_str("---5").unwrap(), -5.0);
    assert_eq!(eval_expr_str("-2^2").unwrap(), -4.0);
    assert_eq!(eval_expr_str("(-2)^2").unwrap(), 4.0);
    assert_eq!(eval_expr_str("2^-3").unwrap(), 0.125);
    assert_eq!(eval_expr_str("-2^-3").unwrap(), -0.125);
    assert_close(
        eval_expr_str("2^-3^2").unwrap(),
        1.0 / 512.0,
        1e-15,
        "2^-3^2",
    );
    assert_eq!(eval_expr_str("-(1 + 2) * -3").unwrap(), 9.0);
    assert_eq!(eval_expr_str("10 + -3").unwrap(), 7.0);
    assert_eq!(eval_expr_str("10 - -3").unwrap(), 13.0);
    assert_eq!(eval_expr_str("12 / -4").unwrap(), -3.0);

    // Numeric literal forms
    assert_eq!(eval_expr_str(".5 + 5.").unwrap(), 5.5);
    assert_eq!(eval_expr_str("1e3 + 2.5e-1 + 1E+1").unwrap(), 1010.25);
}

#[test]
fn expr_all_builtin_functions_and_pi() {
    // min / max
    assert_eq!(eval_expr_str("min(7, 3)").unwrap(), 3.0);
    assert_eq!(eval_expr_str("min(-5, -2)").unwrap(), -5.0);
    assert_eq!(eval_expr_str("max(7, 3)").unwrap(), 7.0);
    assert_eq!(eval_expr_str("max(-5, -2)").unwrap(), -2.0);

    // abs / sqrt
    assert_eq!(eval_expr_str("abs(-12.5)").unwrap(), 12.5);
    assert_eq!(eval_expr_str("abs(0)").unwrap(), 0.0);
    assert_eq!(eval_expr_str("abs(4.25)").unwrap(), 4.25);
    assert_eq!(eval_expr_str("sqrt(0)").unwrap(), 0.0);
    assert_eq!(eval_expr_str("sqrt(81)").unwrap(), 9.0);
    assert_close(eval_expr_str("sqrt(2)").unwrap(), SQRT_2, 1e-15, "sqrt(2)");

    // Trig functions in degrees
    assert_close(eval_expr_str("sin(0)").unwrap(), 0.0, 1e-15, "sin(0)");
    assert_close(eval_expr_str("sin(30)").unwrap(), 0.5, 1e-12, "sin(30)");
    assert_close(eval_expr_str("sin(90)").unwrap(), 1.0, 1e-12, "sin(90)");
    assert_close(eval_expr_str("sin(180)").unwrap(), 0.0, 1e-12, "sin(180)");
    assert_close(eval_expr_str("sin(-30)").unwrap(), -0.5, 1e-12, "sin(-30)");

    assert_close(eval_expr_str("cos(0)").unwrap(), 1.0, 1e-15, "cos(0)");
    assert_close(eval_expr_str("cos(60)").unwrap(), 0.5, 1e-12, "cos(60)");
    assert_close(eval_expr_str("cos(90)").unwrap(), 0.0, 1e-12, "cos(90)");
    assert_close(eval_expr_str("cos(180)").unwrap(), -1.0, 1e-12, "cos(180)");

    assert_close(eval_expr_str("tan(0)").unwrap(), 0.0, 1e-15, "tan(0)");
    assert_close(eval_expr_str("tan(45)").unwrap(), 1.0, 1e-12, "tan(45)");
    assert_close(eval_expr_str("tan(-45)").unwrap(), -1.0, 1e-12, "tan(-45)");
    assert_close(eval_expr_str("tan(135)").unwrap(), -1.0, 1e-12, "tan(135)");

    // pi() and bare pi constant
    assert_eq!(eval_expr_str("pi()").unwrap(), PI);
    assert_eq!(eval_expr_str("pi").unwrap(), PI);
    assert_close(
        eval_expr_str("2 * pi() * 10").unwrap(),
        20.0 * PI,
        1e-12,
        "2*pi()*10",
    );

    // User parameter named `pi` shadows bare `pi`, while `pi()` still returns std::f64::consts::PI
    let table = ParameterTable::parse("pi = 3\nbare = pi * 2\ncall = pi() * 2\n").unwrap();
    let vals = table.evaluate().unwrap();
    assert_eq!(vals["pi"], 3.0);
    assert_eq!(vals["bare"], 6.0);
    assert_eq!(vals["call"], 2.0 * PI);

    // Nested functions & expressions
    assert_close(
        eval_expr_str("max(abs(-sin(30) * 10), sqrt(min(16, 25)))").unwrap(),
        5.0,
        1e-12,
        "nested functions",
    );
}

#[test]
fn expr_syntax_and_function_arity_errors() {
    for bad in [
        "",
        "   ",
        "1 +",
        "* 2",
        "(1 + 2",
        "1 + 2)",
        "1 2",
        ".",
        "1e",
        "1e+",
        "foo(1)",
        "pi(1)",
        "sin()",
        "sin(1, 2)",
        "cos()",
        "tan(1, 2)",
        "abs()",
        "sqrt(1, 2)",
        "min(1)",
        "min(1, 2, 3)",
        "max()",
        "max(1)",
        "a $ b",
    ] {
        assert!(
            matches!(Expr::parse(bad), Err(ParametricError::InvalidInput { .. })),
            "expected InvalidInput for `{bad}`, got {:?}",
            Expr::parse(bad)
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Cycles, unknown & invalid identifiers, limits, non-finite results
// ---------------------------------------------------------------------------

#[test]
fn cycle_detection_names_cycles() {
    // Two-node cycle: a = b + 1; b = a
    let two_node = ParameterTable::parse("a = b + 1\nb = a\n").unwrap();
    let err = two_node.evaluate().unwrap_err();
    assert!(matches!(err, ParametricError::InvalidInput { .. }), "{err}");
    let msg = err.to_string();
    assert!(
        msg.contains("a -> b -> a"),
        "2-node cycle error must name cycle, got: {msg}"
    );

    // Self-cycle: a = a + 1
    let self_cycle = ParameterTable::parse("a = a + 1\n").unwrap();
    let err = self_cycle.evaluate().unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("a -> a"),
        "self-cycle error must name cycle, got: {msg}"
    );

    // Multi-node cycle with unrelated prefix and leaf
    let multi = ParameterTable::parse(
        "lead = alpha + 1\nalpha = beta * 2\nbeta = gamma + 3\ngamma = delta - 1\ndelta = alpha / 2\nok = 42\n",
    )
    .unwrap();
    let err = multi.evaluate().unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("alpha -> beta -> gamma -> delta -> alpha"),
        "multi-node cycle error must name exact cycle, got: {msg}"
    );
    assert!(
        !msg.contains("lead ->") && !msg.contains("ok"),
        "cycle error must not include non-cycle nodes, got: {msg}"
    );

    // Diamond DAG and reverse-alphabetical dependencies are NOT cycles
    let dag = ParameterTable::parse(
        "a = z + y\ny = z * 2\nz = base + 5\nbase = 10\ndiamond = (a + y) / 5\n",
    )
    .unwrap();
    let vals = dag.evaluate().unwrap();
    assert_eq!(vals["base"], 10.0);
    assert_eq!(vals["z"], 15.0);
    assert_eq!(vals["y"], 30.0);
    assert_eq!(vals["a"], 45.0);
    assert_eq!(vals["diamond"], 15.0);
}

#[test]
fn unknown_and_invalid_identifiers_rejected() {
    // Unknown identifier in table evaluation
    let table = ParameterTable::parse("a = 10\nb = a + nonexistent\n").unwrap();
    let err = table.evaluate().unwrap_err();
    assert!(matches!(err, ParametricError::InvalidInput { .. }), "{err}");
    assert!(err.to_string().contains("nonexistent"), "{err}");

    // Unknown identifier in Expr::evaluate directly
    let expr = parse_expr("x + 1").unwrap();
    let err = expr.evaluate(&BTreeMap::new()).unwrap_err();
    assert!(matches!(err, ParametricError::InvalidInput { .. }), "{err}");

    // Invalid identifiers via validate_identifier across set, parse, and evaluate
    for bad_name in ["", "a b", "foo$bar", "x.y", "a/b", "name:1", "α"] {
        let mut t = ParameterTable::new();
        assert!(
            matches!(
                t.set(bad_name, "10"),
                Err(ParametricError::InvalidInput { .. })
            ),
            "set should reject invalid identifier `{bad_name}`"
        );

        let line = format!("{bad_name} = 10\n");
        assert!(
            matches!(
                ParameterTable::parse(&line),
                Err(ParametricError::InvalidInput { .. })
            ),
            "parse should reject invalid identifier `{bad_name}`"
        );

        // Even if inserted directly into public `params` map, evaluate() enforces validate_identifier
        let mut direct = ParameterTable::new();
        direct
            .params
            .insert(bad_name.to_string(), ParamDef::parse("10").unwrap());
        assert!(
            matches!(direct.evaluate(), Err(ParametricError::InvalidInput { .. })),
            "evaluate should reject invalid identifier `{bad_name}`"
        );
    }
}

#[test]
fn resource_limits_depth_input_bytes_and_param_count() {
    // 1. Nesting depth limit (MAX_EXPR_DEPTH = 64)
    // Parentheses: 64 OK, 65 rejected
    let ok_parens = format!(
        "{}42{}",
        "(".repeat(MAX_EXPR_DEPTH),
        ")".repeat(MAX_EXPR_DEPTH)
    );
    assert_eq!(eval_expr_str(&ok_parens).unwrap(), 42.0);
    let bad_parens = format!(
        "{}42{}",
        "(".repeat(MAX_EXPR_DEPTH + 1),
        ")".repeat(MAX_EXPR_DEPTH + 1)
    );
    assert!(matches!(
        parse_expr(&bad_parens),
        Err(ParametricError::ResourceLimit { .. })
    ));

    // Nested unary minus: 64 OK, 65 rejected
    let ok_neg = format!("{}7", "-".repeat(MAX_EXPR_DEPTH));
    assert_eq!(eval_expr_str(&ok_neg).unwrap(), 7.0);
    let bad_neg = format!("{}7", "-".repeat(MAX_EXPR_DEPTH + 1));
    assert!(matches!(
        parse_expr(&bad_neg),
        Err(ParametricError::ResourceLimit { .. })
    ));

    // Nested function calls: 64 OK, 65 rejected (and combined call + unary minus counts depth)
    let ok_calls = format!(
        "{}3{}",
        "abs(".repeat(MAX_EXPR_DEPTH),
        ")".repeat(MAX_EXPR_DEPTH)
    );
    assert_eq!(eval_expr_str(&ok_calls).unwrap(), 3.0);
    let bad_calls = format!(
        "{}3{}",
        "abs(".repeat(MAX_EXPR_DEPTH + 1),
        ")".repeat(MAX_EXPR_DEPTH + 1)
    );
    assert!(matches!(
        parse_expr(&bad_calls),
        Err(ParametricError::ResourceLimit { .. })
    ));
    let ok_mixed_depth = format!(
        "{}-3{}",
        "abs(".repeat(MAX_EXPR_DEPTH - 1),
        ")".repeat(MAX_EXPR_DEPTH - 1)
    );
    assert_eq!(eval_expr_str(&ok_mixed_depth).unwrap(), 3.0);
    let bad_mixed_depth = format!(
        "{}-3{}",
        "abs(".repeat(MAX_EXPR_DEPTH),
        ")".repeat(MAX_EXPR_DEPTH)
    );
    assert!(matches!(
        parse_expr(&bad_mixed_depth),
        Err(ParametricError::ResourceLimit { .. })
    ));

    // Right-associative `^` chain: 64 carets OK, 65 carets rejected
    let ok_pow = format!("{}1", "1^".repeat(MAX_EXPR_DEPTH));
    assert_eq!(eval_expr_str(&ok_pow).unwrap(), 1.0);
    let bad_pow = format!("{}1", "1^".repeat(MAX_EXPR_DEPTH + 1));
    assert!(matches!(
        parse_expr(&bad_pow),
        Err(ParametricError::ResourceLimit { .. })
    ));

    // 2. Input size limit (MAX_INPUT_BYTES = 4096)
    let ok_expr = format!("{}1", " ".repeat(MAX_INPUT_BYTES - 1));
    assert_eq!(ok_expr.len(), MAX_INPUT_BYTES);
    assert_eq!(eval_expr_str(&ok_expr).unwrap(), 1.0);
    assert!(ParamDef::parse(&ok_expr).is_ok());

    let bad_expr = format!("{}1", " ".repeat(MAX_INPUT_BYTES));
    assert_eq!(bad_expr.len(), MAX_INPUT_BYTES + 1);
    assert!(matches!(
        parse_expr(&bad_expr),
        Err(ParametricError::ResourceLimit { .. })
    ));
    assert!(matches!(
        ParamDef::parse(&bad_expr),
        Err(ParametricError::ResourceLimit { .. })
    ));

    let prefix = "a = 1\n";
    let ok_table_text = format!("{prefix}{}", " ".repeat(MAX_INPUT_BYTES - prefix.len()));
    assert_eq!(ok_table_text.len(), MAX_INPUT_BYTES);
    assert_eq!(ParameterTable::parse(&ok_table_text).unwrap().len(), 1);

    let bad_table_text = format!("{ok_table_text} ");
    assert_eq!(bad_table_text.len(), MAX_INPUT_BYTES + 1);
    assert!(matches!(
        ParameterTable::parse(&bad_table_text),
        Err(ParametricError::ResourceLimit { .. })
    ));

    // 3. Parameter count limit (MAX_PARAMETERS = 512)
    // Via ParameterTable::set
    let mut table = ParameterTable::new();
    for i in 0..MAX_PARAMETERS {
        table.set(format!("p{i}"), &format!("{i}")).unwrap();
    }
    assert_eq!(table.len(), MAX_PARAMETERS);
    // Updating an existing parameter at the limit is still allowed
    table.set("p0", "99").unwrap();
    assert_eq!(table.evaluate().unwrap()["p0"], 99.0);
    // Adding a 513th parameter via set fails
    assert!(matches!(
        table.set("p_overflow", "1"),
        Err(ParametricError::ResourceLimit { .. })
    ));

    // Via ParameterTable::parse (compact `pN=1\n` fits within 4096 bytes for 513 params)
    let mut text_512 = String::new();
    for i in 0..MAX_PARAMETERS {
        text_512.push_str(&format!("p{i}=1\n"));
    }
    assert!(text_512.len() <= MAX_INPUT_BYTES);
    assert_eq!(
        ParameterTable::parse(&text_512).unwrap().len(),
        MAX_PARAMETERS
    );

    let text_513 = format!("{text_512}q=1\n");
    assert!(text_513.len() <= MAX_INPUT_BYTES);
    assert!(matches!(
        ParameterTable::parse(&text_513),
        Err(ParametricError::ResourceLimit { .. })
    ));

    // Direct insertion into public `params` map is also rejected by evaluate()
    table
        .params
        .insert("p_direct".to_string(), ParamDef::parse("1").unwrap());
    assert!(matches!(
        table.evaluate(),
        Err(ParametricError::ResourceLimit { .. })
    ));
}

#[test]
fn divide_by_zero_and_non_finite_results_rejected() {
    for expr in [
        "1 / 0",
        "0 / 0",
        "-5 / (2 - 2)",
        "sqrt(-1)",
        "sqrt(-0.0001)",
        "tan(90)",
        "tan(270)",
        "tan(-90)",
        "1e308 * 10",
        "10^1000",
        "0^-1",
        "(-2)^0.5",
        "1e400",
    ] {
        assert!(
            matches!(eval_expr_str(expr), Err(ParametricError::NonFinite { .. })),
            "expected NonFinite for `{expr}`, got {:?}",
            eval_expr_str(expr)
        );
    }

    // Parameter-dependent divide-by-zero and overflow in table.evaluate()
    let div0 = ParameterTable::parse("a = 10\nb = a - 10\nc = a / b\n").unwrap();
    assert!(matches!(
        div0.evaluate(),
        Err(ParametricError::NonFinite { .. })
    ));

    let neg_sqrt = ParameterTable::parse("x = -4\ny = sqrt(x)\n").unwrap();
    assert!(matches!(
        neg_sqrt.evaluate(),
        Err(ParametricError::NonFinite { .. })
    ));
}

// ---------------------------------------------------------------------------
// 3. Text codec: comments, blank lines, byte-stable round-trip
// ---------------------------------------------------------------------------

#[test]
fn text_codec_comments_blank_lines_and_byte_stable_roundtrip() {
    let raw = "\
# Header comment
   # Indented comment

z_height = base / 2   # inline comment
base = 20

# Derived dimensions
a_width = base * 2 # width = 40
m_depth = min(a_width, base * 1.5)
   
";
    let t1 = ParameterTable::parse(raw).unwrap();
    assert_eq!(t1.len(), 4);
    assert_eq!(t1.get("base").unwrap().source, "20");
    assert_eq!(t1.get("z_height").unwrap().source, "base / 2");

    let s1 = t1.to_text();
    // Deterministic sorted order
    assert_eq!(
        s1,
        "a_width = base * 2\nbase = 20\nm_depth = min(a_width, base * 1.5)\nz_height = base / 2\n"
    );

    // Byte-stable round-trip
    let t2 = ParameterTable::parse(&s1).unwrap();
    let s2 = t2.to_text();
    assert_eq!(t1, t2);
    assert_eq!(s1, s2);
    assert_eq!(t1.evaluate().unwrap(), t2.evaluate().unwrap());

    // Empty / comment-only table round-trips cleanly
    let empty = ParameterTable::parse("# only comments\n\n   # more\n").unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.to_text(), "");
    assert_eq!(ParameterTable::parse(&empty.to_text()).unwrap(), empty);

    // Duplicate parameter in text rejected
    assert!(matches!(
        ParameterTable::parse("a = 1\na = 2\n"),
        Err(ParametricError::DuplicateId { .. })
    ));

    // Malformed lines and NUL bytes rejected
    for bad in [
        "no_equals_sign\n",
        "a =\n",
        "= 5\n",
        "a = 1\0\n",
        "a = b = 1\n",
    ] {
        assert!(
            matches!(
                ParameterTable::parse(bad),
                Err(ParametricError::InvalidInput { .. })
            ),
            "expected InvalidInput for `{bad:?}`"
        );
    }
}

// ---------------------------------------------------------------------------
// 4. compile_bindings: Group command, skipping unchanged, duplicate & error checks
// ---------------------------------------------------------------------------

#[test]
fn compile_bindings_group_skip_unchanged_and_reject_errors() {
    let doc = doc_from_features(prism_features(20.0, 10.0, 5.0));
    let table = ParameterTable::parse("w_p = 35\nd_p = 10\nh_p = w_p / 2\n").unwrap();

    // `d` is unchanged (10.0 == 10.0), `w` (20 -> 35) and `h` (5 -> 17.5) changed
    let bindings = vec![
        ParameterBinding::new(FeatureId(1), "w", "w_p"),
        ParameterBinding::new(FeatureId(1), "d", "d_p"),
        ParameterBinding::new(FeatureId(2), "h", "h_p"),
    ];

    let cmd = compile_bindings(&doc, &table, &bindings).unwrap();
    assert_eq!(
        cmd,
        Command::Group {
            label: "parameters".to_string(),
            commands: vec![
                Command::EditDimension {
                    feature_id: FeatureId(1),
                    dim_name: "w".to_string(),
                    old_value_mm: 20.0,
                    new_value_mm: 35.0,
                },
                Command::EditDimension {
                    feature_id: FeatureId(2),
                    dim_name: "h".to_string(),
                    old_value_mm: 5.0,
                    new_value_mm: 17.5,
                },
            ],
        }
    );

    // One parameter driving multiple distinct dimensions is allowed
    let shared_param_bindings = vec![
        ParameterBinding::new(FeatureId(1), "w", "w_p"),
        ParameterBinding::new(FeatureId(1), "d", "w_p"),
        ParameterBinding::new(FeatureId(2), "h", "w_p"),
    ];
    let shared_cmd = compile_bindings(&doc, &table, &shared_param_bindings).unwrap();
    match shared_cmd {
        Command::Group { label, commands } => {
            assert_eq!(label, "parameters");
            assert_eq!(commands.len(), 3);
        }
        other => panic!("expected Command::Group, got {other:?}"),
    }

    // All-unchanged bindings (including within 1e-12) yields empty Group
    let unchanged_table = ParameterTable::parse("w_p = 20\nd_p = 10 + 1e-13\nh_p = 5\n").unwrap();
    let unchanged_cmd = compile_bindings(&doc, &unchanged_table, &bindings).unwrap();
    assert_eq!(
        unchanged_cmd,
        Command::Group {
            label: "parameters".to_string(),
            commands: vec![],
        }
    );

    // Duplicate (feature_id, dim_name) rejected (both changed and unchanged)
    let dup_changed = vec![
        ParameterBinding::new(FeatureId(1), "w", "w_p"),
        ParameterBinding::new(FeatureId(1), "w", "h_p"),
    ];
    assert!(matches!(
        compile_bindings(&doc, &table, &dup_changed),
        Err(ParametricError::DuplicateId { .. })
    ));

    let dup_unchanged = vec![
        ParameterBinding::new(FeatureId(1), "d", "d_p"),
        ParameterBinding::new(FeatureId(1), "d", "d_p"),
    ];
    assert!(matches!(
        compile_bindings(&doc, &table, &dup_unchanged),
        Err(ParametricError::DuplicateId { .. })
    ));

    // Unknown parameter rejected
    let unknown_param = vec![ParameterBinding::new(FeatureId(1), "w", "no_such_param")];
    assert!(matches!(
        compile_bindings(&doc, &table, &unknown_param),
        Err(ParametricError::InvalidInput { .. })
    ));

    // Missing feature rejected
    let missing_feature = vec![ParameterBinding::new(FeatureId(99), "w", "w_p")];
    assert!(matches!(
        compile_bindings(&doc, &table, &missing_feature),
        Err(ParametricError::MissingReference { .. })
    ));

    // Missing dimension on existing feature rejected
    let missing_dim = vec![ParameterBinding::new(FeatureId(1), "missing_dim", "w_p")];
    assert!(matches!(
        compile_bindings(&doc, &table, &missing_dim),
        Err(ParametricError::MissingReference { .. })
    ));

    // Invalid binding identifiers rejected
    let bad_dim_ident = vec![ParameterBinding::new(FeatureId(1), "bad dim", "w_p")];
    assert!(matches!(
        compile_bindings(&doc, &table, &bad_dim_ident),
        Err(ParametricError::InvalidInput { .. })
    ));
    let bad_param_ident = vec![ParameterBinding::new(FeatureId(1), "w", "bad$param")];
    assert!(matches!(
        compile_bindings(&doc, &table, &bad_param_ident),
        Err(ParametricError::InvalidInput { .. })
    ));
}

// ---------------------------------------------------------------------------
// 5. Pure document path: apply_command_to_document / unapply_command_from_document
// ---------------------------------------------------------------------------

#[test]
fn pure_document_apply_and_unapply_restores_exact_document() {
    let (_crate_dir, config) = load_config();
    let mut doc = doc_from_features(prism_features(20.0, 10.0, 5.0));
    let original = doc.clone();

    let table =
        ParameterTable::parse("base = 24\nw_p = base * 2\nd_p = base\nh_p = base / 2\n").unwrap();
    let bindings = vec![
        ParameterBinding::new(FeatureId(1), "w", "w_p"),
        ParameterBinding::new(FeatureId(1), "d", "d_p"),
        ParameterBinding::new(FeatureId(2), "h", "h_p"),
    ];

    let cmd = compile_bindings(&doc, &table, &bindings).unwrap();

    let touched = apply_command_to_document(&mut doc, &cmd, &config).unwrap();
    assert_eq!(touched, vec![FeatureId(1), FeatureId(2)]);
    assert_eq!(get_dimension_value(&doc, FeatureId(1), "w").unwrap(), 48.0);
    assert_eq!(get_dimension_value(&doc, FeatureId(1), "d").unwrap(), 24.0);
    assert_eq!(get_dimension_value(&doc, FeatureId(2), "h").unwrap(), 12.0);
    assert_ne!(doc, original);

    let (dirty, removed) = unapply_command_from_document(&mut doc, &cmd, &config).unwrap();
    assert_eq!(dirty, vec![FeatureId(1), FeatureId(2)]);
    assert!(removed.is_empty());
    assert_eq!(doc, original);

    // Also verify via CommandHistory apply_and_record / undo_document / redo_document
    let mut hist = CommandHistory::new();
    hist.apply_and_record(&mut doc, cmd, &config).unwrap();
    assert_eq!(get_dimension_value(&doc, FeatureId(1), "w").unwrap(), 48.0);
    assert_eq!(get_dimension_value(&doc, FeatureId(2), "h").unwrap(), 12.0);

    hist.undo_document(&mut doc, &config).unwrap();
    assert_eq!(doc, original);

    hist.redo_document(&mut doc, &config).unwrap();
    assert_eq!(get_dimension_value(&doc, FeatureId(1), "w").unwrap(), 48.0);
    assert_eq!(get_dimension_value(&doc, FeatureId(1), "d").unwrap(), 24.0);
    assert_eq!(get_dimension_value(&doc, FeatureId(2), "h").unwrap(), 12.0);
}

// ---------------------------------------------------------------------------
// 6. PartSession: apply_parameters regeneration, atomic undo, 0-changed case
// ---------------------------------------------------------------------------

#[test]
fn session_apply_parameters_regenerates_all_bound_dims_and_atomic_undo() {
    let (_crate_dir, config) = load_config();
    let mut session = PartSession::new(config.clone()).unwrap();
    for node in prism_features(20.0, 15.0, 10.0) {
        session.apply_command(Command::AddFeature(node)).unwrap();
    }

    let bindings = vec![
        ParameterBinding::new(FeatureId(1), "w", "width"),
        ParameterBinding::new(FeatureId(1), "d", "depth"),
        ParameterBinding::new(FeatureId(2), "h", "height"),
    ];

    // Baseline table matches current dimensions -> 0-changed-bindings case
    let mut table =
        ParameterTable::parse("base = 10\nwidth = base * 2\ndepth = base * 1.5\nheight = base\n")
            .unwrap();

    let base_rev = session.revision();
    let base_cursor = session.history().cursor();
    let base_features = session.document().features.clone();
    let base_mp = session.final_solid().unwrap().mass_properties().unwrap();
    assert_close(
        base_mp.volume_mm3,
        20.0 * 15.0 * 10.0,
        1e-9,
        "baseline volume",
    );

    // 0 changed bindings: returns Ok(0), no revision bump, no history entry
    let changed0 = apply_parameters(&mut session, &table, &bindings).unwrap();
    assert_eq!(changed0, 0);
    assert_eq!(session.revision(), base_rev);
    assert_eq!(session.history().cursor(), base_cursor);
    assert_eq!(session.document().features, base_features);

    // Empty bindings slice also returns Ok(0) with no history mutation
    assert_eq!(apply_parameters(&mut session, &table, &[]).unwrap(), 0);
    assert_eq!(session.revision(), base_rev);
    assert_eq!(session.history().cursor(), base_cursor);

    // Change ONE driving parameter (`base: 10 -> 16`) -> updates width=32, depth=24, height=16
    table.set("base", "16").unwrap();
    let changed = apply_parameters(&mut session, &table, &bindings).unwrap();
    assert_eq!(changed, 3);
    assert_eq!(session.revision(), base_rev + 1);
    assert_eq!(session.history().cursor(), base_cursor + 1);

    let edit_rev = session.revision();
    assert_eq!(session.feature_revisions()[&FeatureId(1)], edit_rev);
    assert_eq!(session.feature_revisions()[&FeatureId(2)], edit_rev);
    assert_eq!(
        get_dimension_value(session.document(), FeatureId(1), "w").unwrap(),
        32.0
    );
    assert_eq!(
        get_dimension_value(session.document(), FeatureId(1), "d").unwrap(),
        24.0
    );
    assert_eq!(
        get_dimension_value(session.document(), FeatureId(2), "h").unwrap(),
        16.0
    );

    let edit_mp = session.final_solid().unwrap().mass_properties().unwrap();
    let expected_vol = 32.0 * 24.0 * 16.0;
    let expected_area = 2.0 * (32.0 * 24.0 + 24.0 * 16.0 + 32.0 * 16.0);
    assert_close(edit_mp.volume_mm3, expected_vol, 1e-8, "edited volume");
    assert_close(edit_mp.surface_area_mm2, expected_area, 1e-8, "edited area");

    let bounds = session.final_solid().unwrap().bounds().unwrap();
    assert_close(bounds.max[0] - bounds.min[0], 32.0, 1e-9, "bounds dx");
    assert_close(bounds.max[1] - bounds.min[1], 24.0, 1e-9, "bounds dy");
    assert_close(bounds.max[2] - bounds.min[2], 16.0, 1e-9, "bounds dz");

    // Reapplying the exact same table is now a 0-change no-op
    assert_eq!(
        apply_parameters(&mut session, &table, &bindings).unwrap(),
        0
    );
    assert_eq!(session.revision(), edit_rev);
    assert_eq!(session.history().cursor(), base_cursor + 1);

    // Save/reopen and clean rebuild match incremental regeneration
    let reopened = session.save_and_reopen().unwrap();
    assert_eq!(
        reopened.save_to_string().unwrap(),
        session.save_to_string().unwrap()
    );
    let mut clean = PartSession::from_document(
        session.document().clone(),
        session.history().clone(),
        config,
    )
    .unwrap();
    clean.regenerate_all().unwrap();
    assert_close(
        clean
            .final_solid()
            .unwrap()
            .mass_properties()
            .unwrap()
            .volume_mm3,
        edit_mp.volume_mm3,
        1e-10,
        "clean rebuild volume",
    );

    // Single atomic undo restores ALL three bound dimensions and geometry at once
    session.undo().unwrap();
    assert_eq!(session.history().cursor(), base_cursor);
    assert_eq!(session.document().features, base_features);
    assert_eq!(
        get_dimension_value(session.document(), FeatureId(1), "w").unwrap(),
        20.0
    );
    assert_eq!(
        get_dimension_value(session.document(), FeatureId(1), "d").unwrap(),
        15.0
    );
    assert_eq!(
        get_dimension_value(session.document(), FeatureId(2), "h").unwrap(),
        10.0
    );
    let undo_mp = session.final_solid().unwrap().mass_properties().unwrap();
    assert_close(undo_mp.volume_mm3, base_mp.volume_mm3, 1e-9, "undo volume");
    assert_close(
        undo_mp.surface_area_mm2,
        base_mp.surface_area_mm2,
        1e-9,
        "undo area",
    );

    // Single atomic redo reapplies all three bound dimensions at once
    session.redo().unwrap();
    assert_eq!(
        get_dimension_value(session.document(), FeatureId(1), "w").unwrap(),
        32.0
    );
    assert_eq!(
        get_dimension_value(session.document(), FeatureId(1), "d").unwrap(),
        24.0
    );
    assert_eq!(
        get_dimension_value(session.document(), FeatureId(2), "h").unwrap(),
        16.0
    );
    let redo_mp = session.final_solid().unwrap().mass_properties().unwrap();
    assert_close(redo_mp.volume_mm3, expected_vol, 1e-8, "redo volume");
}

#[test]
fn session_apply_parameters_mixed_part_and_atomic_rollback() {
    let (_crate_dir, config) = load_config();
    let mut session = PartSession::new(config).unwrap();
    for cmd in build_mixed_commands(20.0) {
        session.apply_command(cmd).unwrap();
    }

    // Bind dimensions across three different features (revolve sketch, boss sketch, boss extrude)
    let bindings = vec![
        ParameterBinding::new(FeatureId(1), "R2", "upper_r"),
        ParameterBinding::new(FeatureId(3), "boss_w", "bw"),
        ParameterBinding::new(FeatureId(4), "boss_h", "bh"),
    ];

    let baseline_features = session.document().features.clone();
    let (base_vol, base_area) = mixed_analytic_params(20.0, 14.0, 12.0, 10.0);
    let mp0 = session.final_solid().unwrap().mass_properties().unwrap();
    assert_close(mp0.volume_mm3, base_vol, 1e-7, "mixed baseline volume");
    assert_close(mp0.surface_area_mm2, base_area, 1e-7, "mixed baseline area");

    // Drive all three dimensions from a single driving parameter `drive`
    let table =
        ParameterTable::parse("drive = 24\nupper_r = drive\nbw = drive * 0.75\nbh = drive / 2\n")
            .unwrap();
    let changed = apply_parameters(&mut session, &table, &bindings).unwrap();
    assert_eq!(changed, 3);

    let edit_rev = session.revision();
    for fid in 1..=6 {
        assert_eq!(
            session.feature_revisions()[&FeatureId(fid)],
            edit_rev,
            "feature {fid} should regenerate after parameter update"
        );
    }

    let (edit_vol, edit_area) = mixed_analytic_params(24.0, 18.0, 12.0, 12.0);
    let mp1 = session.final_solid().unwrap().mass_properties().unwrap();
    assert_close(mp1.volume_mm3, edit_vol, 1e-7, "mixed edited volume");
    assert_close(mp1.surface_area_mm2, edit_area, 1e-7, "mixed edited area");

    // Atomic rollback if a parameter update fails validation (e.g., negative dimension)
    let pre_fail_bytes = session.save_to_string().unwrap();
    let pre_fail_rev = session.revision();
    let pre_fail_cursor = session.history().cursor();
    let bad_table =
        ParameterTable::parse("drive = 22\nupper_r = drive\nbw = -5\nbh = 11\n").unwrap();
    assert!(apply_parameters(&mut session, &bad_table, &bindings).is_err());
    assert_eq!(session.revision(), pre_fail_rev);
    assert_eq!(session.history().cursor(), pre_fail_cursor);
    assert_eq!(session.save_to_string().unwrap(), pre_fail_bytes);

    // Single undo reverts all three features back to exact baseline
    session.undo().unwrap();
    assert_eq!(session.document().features, baseline_features);
    let mp_undo = session.final_solid().unwrap().mass_properties().unwrap();
    assert_close(mp_undo.volume_mm3, base_vol, 1e-7, "mixed undo volume");
    assert_close(mp_undo.surface_area_mm2, base_area, 1e-7, "mixed undo area");
}
