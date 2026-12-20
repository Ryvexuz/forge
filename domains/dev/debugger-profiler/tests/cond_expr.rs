use std::collections::BTreeMap;

use debugger_profiler::cond_expr::{
    BinOp, CondError, Expr, MAX_DEPTH, MAX_SOURCE_LEN, UnOp, eval, parse, should_break,
};

fn vars(pairs: &[(&str, i64)]) -> BTreeMap<String, i64> {
    pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

fn ev(src: &str) -> Result<i64, CondError> {
    ev_with(src, &[])
}

fn ev_with(src: &str, pairs: &[(&str, i64)]) -> Result<i64, CondError> {
    let expr = parse(src)?;
    eval(&expr, &vars(pairs))
}

fn canon(src: &str) -> String {
    parse(src)
        .unwrap_or_else(|e| panic!("parse {src:?}: {e}"))
        .to_canonical()
}

fn int(v: i64) -> Box<Expr> {
    Box::new(Expr::Int(v))
}

fn var(name: &str) -> Box<Expr> {
    Box::new(Expr::Var(name.to_string()))
}

#[test]
fn decimal_hex_binary_and_underscore_literals() {
    assert_eq!(parse("42"), Ok(Expr::Int(42)));
    assert_eq!(parse("0"), Ok(Expr::Int(0)));
    assert_eq!(parse("007"), Ok(Expr::Int(7)));
    assert_eq!(parse("0x2A"), Ok(Expr::Int(42)));
    assert_eq!(parse("0XfF"), Ok(Expr::Int(255)));
    assert_eq!(parse("0b101010"), Ok(Expr::Int(42)));
    assert_eq!(parse("0B1"), Ok(Expr::Int(1)));
    assert_eq!(parse("1_000_000"), Ok(Expr::Int(1_000_000)));
    assert_eq!(parse("0xFF_FF"), Ok(Expr::Int(0xFFFF)));
    assert_eq!(parse("0b1111_0000"), Ok(Expr::Int(0xF0)));
    assert_eq!(parse("9223372036854775807"), Ok(Expr::Int(i64::MAX)));
    assert_eq!(parse("0x7fff_ffff_ffff_ffff"), Ok(Expr::Int(i64::MAX)));
}

#[test]
fn malformed_literals_are_lex_errors() {
    assert_eq!(parse("0x"), Err(CondError::Lex { pos: 2 }));
    assert_eq!(parse("0b"), Err(CondError::Lex { pos: 2 }));
    assert_eq!(parse("0x_"), Err(CondError::Lex { pos: 2 }));
    assert_eq!(parse("0b102"), Err(CondError::Lex { pos: 4 }));
    assert_eq!(parse("0x1g"), Err(CondError::Lex { pos: 3 }));
    assert_eq!(parse("12abc"), Err(CondError::Lex { pos: 2 }));
    assert_eq!(parse("1.5"), Err(CondError::Lex { pos: 1 }));
}

#[test]
fn literals_above_i64_max_overflow() {
    assert_eq!(parse("9223372036854775808"), Err(CondError::Overflow));
    assert_eq!(parse("0x8000000000000000"), Err(CondError::Overflow));
    assert_eq!(parse("18446744073709551616"), Err(CondError::Overflow));
    assert_eq!(parse("1 + 9223372036854775808"), Err(CondError::Overflow));
    // 2^63 after binary minus is still an overflowing literal.
    assert_eq!(parse("0 - 9223372036854775808"), Err(CondError::Overflow));
}

#[test]
fn i64_min_literal() {
    assert_eq!(parse("-9223372036854775808"), Ok(Expr::Int(i64::MIN)));
    assert_eq!(parse("- 9223372036854775808"), Ok(Expr::Int(i64::MIN)));
    assert_eq!(parse("-0x8000_0000_0000_0000"), Ok(Expr::Int(i64::MIN)));
    assert_eq!(ev("-9223372036854775808"), Ok(i64::MIN));
    assert_eq!(ev("-9223372036854775808 + 1"), Ok(i64::MIN + 1));
    assert_eq!(
        ev("x == -9223372036854775808",),
        Err(CondError::UnknownVar("x".into()))
    );
    assert_eq!(
        ev_with("x == -9223372036854775808", &[("x", i64::MIN)]),
        Ok(1)
    );
    // Negating it again overflows.
    assert_eq!(ev("-(-9223372036854775808)"), Err(CondError::Overflow));
    assert_eq!(ev("--9223372036854775808"), Err(CondError::Overflow));
    // Other negative literals are ordinary negation.
    assert_eq!(parse("-5"), Ok(Expr::Unary(UnOp::Neg, int(5))));
    assert_eq!(ev("-9223372036854775807"), Ok(-i64::MAX));
}

#[test]
fn precedence_table() {
    assert_eq!(ev("1 + 2 * 3"), Ok(7));
    assert_eq!(canon("1+2*3"), "(1 + (2 * 3))");
    assert_eq!(ev("1 << 2 + 1"), Ok(8));
    assert_eq!(canon("1<<2+1"), "(1 << (2 + 1))");
    assert_eq!(canon("a&b==c"), "(a & (b == c))");
    assert_eq!(
        ev_with("a & b == c", &[("a", 3), ("b", 2), ("c", 2)]),
        Ok(1)
    );
    assert_eq!(canon("a|b^c&d"), "(a | (b ^ (c & d)))");
    assert_eq!(canon("a||b&&c"), "(a || (b && c))");
    assert_eq!(canon("a<b==c>d"), "((a < b) == (c > d))");
    assert_eq!(canon("a>>1<b"), "((a >> 1) < b)");
    assert_eq!(canon("a&&b|c"), "(a && (b | c))");
    assert_eq!(canon("-a*b"), "((-a) * b)");
    assert_eq!(canon("(1+2)*3"), "((1 + 2) * 3)");
    assert_eq!(ev("(1 + 2) * 3"), Ok(9));
}

#[test]
fn binary_operators_are_left_associative() {
    assert_eq!(ev("10 - 3 - 2"), Ok(5));
    assert_eq!(canon("10-3-2"), "((10 - 3) - 2)");
    assert_eq!(ev("100 / 10 / 5"), Ok(2));
    assert_eq!(canon("100/10/5"), "((100 / 10) / 5)");
    assert_eq!(ev("17 % 5 % 3"), Ok(2));
    assert_eq!(ev("1 << 2 << 3"), Ok(32));
    assert_eq!(canon("a==b==c"), "((a == b) == c)");
}

#[test]
fn unary_chains() {
    let v = &[("x", 5)];
    assert_eq!(ev_with("!!x", v), Ok(1));
    assert_eq!(ev_with("!x", v), Ok(0));
    assert_eq!(ev_with("!!!x", &[("x", 0)]), Ok(1));
    assert_eq!(ev_with("-~x", v), Ok(6));
    assert_eq!(ev_with("~-x", v), Ok(4));
    assert_eq!(ev_with("~~x", v), Ok(5));
    assert_eq!(ev_with("- -x", v), Ok(5));
    assert_eq!(ev_with("--x", v), Ok(5));
    assert_eq!(
        parse("-~x"),
        Ok(Expr::Unary(
            UnOp::Neg,
            Box::new(Expr::Unary(UnOp::BitNot, var("x")))
        ))
    );
}

#[test]
fn comparisons_yield_zero_or_one() {
    assert_eq!(ev("3 < 4"), Ok(1));
    assert_eq!(ev("4 < 4"), Ok(0));
    assert_eq!(ev("4 <= 4"), Ok(1));
    assert_eq!(ev("5 > 4"), Ok(1));
    assert_eq!(ev("4 >= 5"), Ok(0));
    assert_eq!(ev("7 == 7"), Ok(1));
    assert_eq!(ev("7 != 7"), Ok(0));
    assert_eq!(ev("-1 < 0"), Ok(1));
    assert_eq!(ev("5 && 9"), Ok(1));
    assert_eq!(ev("0 || -3"), Ok(1));
    assert_eq!(ev("0 || 0"), Ok(0));
}

#[test]
fn bitwise_and_arithmetic_ops() {
    assert_eq!(ev("0xF0 | 0x0F"), Ok(0xFF));
    assert_eq!(ev("0xFF & 0x0F"), Ok(0x0F));
    assert_eq!(ev("0xFF ^ 0x0F"), Ok(0xF0));
    assert_eq!(ev("~0"), Ok(-1));
    assert_eq!(ev("-7 / 2"), Ok(-3));
    assert_eq!(ev("-7 % 2"), Ok(-1));
    assert_eq!(ev("-8 >> 1"), Ok(-4));
    assert_eq!(ev("-1 << 63"), Ok(i64::MIN));
}

#[test]
fn logical_short_circuit_protects_rhs() {
    assert_eq!(ev("0 && 1 / 0"), Ok(0));
    assert_eq!(ev("1 || 1 / 0"), Ok(1));
    assert_eq!(ev("0 && missing"), Ok(0));
    assert_eq!(ev("1 || missing"), Ok(1));
    assert_eq!(ev_with("p != 0 && 100 / p > 3", &[("p", 0)]), Ok(0));
    assert_eq!(ev_with("p != 0 && 100 / p > 3", &[("p", 20)]), Ok(1));
    // Without short-circuit the error surfaces.
    assert_eq!(ev("1 && 1 / 0"), Err(CondError::DivByZero));
    assert_eq!(
        ev("0 || missing"),
        Err(CondError::UnknownVar("missing".into()))
    );
    assert_eq!(ev("0 & 1 / 0"), Err(CondError::DivByZero));
}

#[test]
fn unknown_variable() {
    assert_eq!(
        ev_with("a + b", &[("a", 1)]),
        Err(CondError::UnknownVar("b".into()))
    );
    assert_eq!(ev_with("a + b", &[("a", 1), ("b", 2)]), Ok(3));
}

#[test]
fn division_and_remainder_by_zero() {
    assert_eq!(ev("1 / 0"), Err(CondError::DivByZero));
    assert_eq!(ev("1 % 0"), Err(CondError::DivByZero));
    assert_eq!(
        ev_with("x / (y - y)", &[("x", 4), ("y", 9)]),
        Err(CondError::DivByZero)
    );
    assert_eq!(ev("-9223372036854775808 / 0"), Err(CondError::DivByZero));
}

#[test]
fn overflow_add_mul_neg_div() {
    assert_eq!(ev("9223372036854775807 + 1"), Err(CondError::Overflow));
    assert_eq!(ev("-9223372036854775808 - 1"), Err(CondError::Overflow));
    assert_eq!(ev("4611686018427387904 * 2"), Err(CondError::Overflow));
    assert_eq!(ev("4611686018427387904 * -2"), Ok(i64::MIN));
    assert_eq!(ev_with("-x", &[("x", i64::MIN)]), Err(CondError::Overflow));
    assert_eq!(ev("-9223372036854775808 / -1"), Err(CondError::Overflow));
    assert_eq!(ev("-9223372036854775808 % -1"), Err(CondError::Overflow));
    assert_eq!(ev("1 << 63"), Err(CondError::Overflow));
    assert_eq!(ev("3 << 62"), Err(CondError::Overflow));
    assert_eq!(ev("1 << 62"), Ok(1 << 62));
}

#[test]
fn shift_count_range() {
    assert_eq!(ev("1 << 0"), Ok(1));
    assert_eq!(ev("-1 >> 63"), Ok(-1));
    assert_eq!(ev("1 << 64"), Err(CondError::ShiftOutOfRange));
    assert_eq!(ev("1 >> 64"), Err(CondError::ShiftOutOfRange));
    assert_eq!(ev("1 << -1"), Err(CondError::ShiftOutOfRange));
    assert_eq!(ev("1 >> -1"), Err(CondError::ShiftOutOfRange));
    assert_eq!(
        ev_with("1 << n", &[("n", i64::MAX)]),
        Err(CondError::ShiftOutOfRange)
    );
}

#[test]
fn deep_nesting_limit() {
    // A tree exactly MAX_DEPTH deep is accepted.
    let ok = format!("{}x", "-".repeat(MAX_DEPTH - 1));
    assert!(parse(&ok).is_ok());
    let too_deep = format!("{}x", "-".repeat(MAX_DEPTH));
    assert_eq!(parse(&too_deep), Err(CondError::TooDeep));

    let parens_ok = format!("{}1{}", "(".repeat(MAX_DEPTH), ")".repeat(MAX_DEPTH));
    assert_eq!(parse(&parens_ok), Ok(Expr::Int(1)));
    let parens_deep = format!(
        "{}1{}",
        "(".repeat(MAX_DEPTH + 1),
        ")".repeat(MAX_DEPTH + 1)
    );
    assert_eq!(parse(&parens_deep), Err(CondError::TooDeep));

    // Long left-associative chains build deep trees too.
    let chain = vec!["1"; MAX_DEPTH + 1].join("+");
    assert_eq!(parse(&chain), Err(CondError::TooDeep));
    let chain_ok = vec!["1"; MAX_DEPTH].join("+");
    assert_eq!(ev(&chain_ok), Ok(MAX_DEPTH as i64));

    // Right-nested chains.
    let right = format!("{}1{}", "1+(".repeat(300), ")".repeat(300));
    assert_eq!(parse(&right), Err(CondError::TooDeep));

    // Hand-built trees deeper than the limit are rejected by eval, not overflowed.
    let mut e = Expr::Int(1);
    for _ in 0..(MAX_DEPTH * 4) {
        e = Expr::Unary(UnOp::BitNot, Box::new(e));
    }
    assert_eq!(eval(&e, &BTreeMap::new()), Err(CondError::TooDeep));
    assert_eq!(e.to_canonical().len(), MAX_DEPTH * 4 * 3 + 1);
}

#[test]
fn too_long_input() {
    let max = format!("1{}", " ".repeat(MAX_SOURCE_LEN - 1));
    assert_eq!(max.len(), MAX_SOURCE_LEN);
    assert_eq!(parse(&max), Ok(Expr::Int(1)));
    let long = format!("1{}", " ".repeat(MAX_SOURCE_LEN));
    assert_eq!(parse(&long), Err(CondError::TooLong));
    assert_eq!(
        should_break(&long, &BTreeMap::new()),
        Err(CondError::TooLong)
    );
}

#[test]
fn lexer_error_positions() {
    assert_eq!(parse("a = 1"), Err(CondError::Lex { pos: 2 }));
    assert_eq!(parse("1 + $x"), Err(CondError::Lex { pos: 4 }));
    assert_eq!(parse("x @ y"), Err(CondError::Lex { pos: 2 }));
    assert_eq!(parse("a ? b : c"), Err(CondError::Lex { pos: 2 }));
    // Non-ASCII reports the byte offset of its first byte.
    assert_eq!(parse("ab + é"), Err(CondError::Lex { pos: 5 }));
    assert_eq!(parse("1 +\t#"), Err(CondError::Lex { pos: 4 }));
}

#[test]
fn unbalanced_parens_report_position() {
    match parse("(1 + 2") {
        Err(CondError::Parse { pos, msg }) => {
            assert_eq!(pos, 6);
            assert!(msg.contains("')'"), "{msg}");
            assert!(msg.contains("byte 0"), "{msg}");
        }
        other => panic!("{other:?}"),
    }
    match parse("((a) + (b)") {
        Err(CondError::Parse { pos, .. }) => assert_eq!(pos, 10),
        other => panic!("{other:?}"),
    }
    match parse("1 + 2)") {
        Err(CondError::Parse { pos, msg }) => {
            assert_eq!(pos, 5);
            assert!(msg.contains("unmatched"), "{msg}");
        }
        other => panic!("{other:?}"),
    }
    match parse(")") {
        Err(CondError::Parse { pos, .. }) => assert_eq!(pos, 0),
        other => panic!("{other:?}"),
    }
    match parse("()") {
        Err(CondError::Parse { pos, .. }) => assert_eq!(pos, 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn empty_and_incomplete_input() {
    for (src, want) in [
        ("", 0),
        ("   ", 3),
        ("\t\n", 2),
        ("1 +", 3),
        ("!", 1),
        ("a *", 3),
    ] {
        match parse(src) {
            Err(CondError::Parse { pos, .. }) => assert_eq!(pos, want, "{src:?}"),
            other => panic!("{src:?}: {other:?}"),
        }
    }
    match parse("* 2") {
        Err(CondError::Parse { pos, msg }) => {
            assert_eq!(pos, 0);
            assert!(msg.contains('*'), "{msg}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn trailing_garbage() {
    for (src, want) in [
        ("1 2", 2),
        ("a b", 2),
        ("(1) (2)", 4),
        ("x == 1 y", 7),
        ("1 !", 2),
    ] {
        match parse(src) {
            Err(CondError::Parse { pos, .. }) => assert_eq!(pos, want, "{src:?}"),
            other => panic!("{src:?}: {other:?}"),
        }
    }
}

#[test]
fn dotted_identifiers() {
    assert_eq!(parse("self.len"), Ok(Expr::Var("self.len".into())));
    assert_eq!(parse("_a.b_2.c"), Ok(Expr::Var("_a.b_2.c".into())));
    assert_eq!(
        parse("frame.depth>3"),
        Ok(Expr::Binary(BinOp::Gt, var("frame.depth"), int(3)))
    );
    assert_eq!(
        ev_with(
            "frame.depth > 3 && self.len",
            &[("frame.depth", 4), ("self.len", 2)]
        ),
        Ok(1)
    );
    // An identifier cannot start with a digit or a dot.
    assert!(matches!(parse(".x"), Err(CondError::Lex { pos: 0 })));
}

#[test]
fn canonical_roundtrip() {
    let sources = [
        "1",
        "x",
        "a.b.c",
        "-x",
        "!x",
        "~x",
        "-~!x",
        "-5",
        "-9223372036854775808",
        "-(-9223372036854775808)",
        "--9223372036854775808",
        "9223372036854775807",
        "1 + 2 * 3",
        "(1 + 2) * 3",
        "10 - 3 - 2",
        "10 - (3 - 2)",
        "100 / 10 / 5 % 3",
        "1 << 2 + 1",
        "a >> b << c",
        "a & b == c",
        "a | b ^ c & d",
        "a || b && c || d",
        "(a || b) && (c || d)",
        "a < b == c >= d",
        "a <= b != c > d",
        "!(a && b) || ~c & 0xFF",
        "x - -y",
        "-a * -b / -c",
        "0b1010_1010 ^ 0xdead_beef",
        "p != 0 && 100 / p > 3 || frame.depth >= 12",
    ];
    assert_eq!(sources.len(), 30);
    for src in sources {
        let e = parse(src).unwrap_or_else(|err| panic!("{src:?}: {err}"));
        let c = e.to_canonical();
        assert_eq!(parse(&c).as_ref(), Ok(&e), "{src:?} -> {c:?}");
        // Canonical form is a fixed point.
        assert_eq!(parse(&c).map(|e| e.to_canonical()), Ok(c.clone()));
        assert_eq!(e.to_string(), c);
    }
    // Deepest accepted trees also roundtrip within the limits.
    for src in [
        format!("{}x", "-".repeat(MAX_DEPTH - 1)),
        vec!["1"; MAX_DEPTH].join("+"),
        format!(
            "{}1{}",
            "1+(".repeat(MAX_DEPTH - 1),
            ")".repeat(MAX_DEPTH - 1)
        ),
    ] {
        let e = parse(&src).unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(parse(&e.to_canonical()), Ok(e));
    }
}

#[test]
fn canonical_format_examples() {
    assert_eq!(canon("-9223372036854775808"), "(-9223372036854775808)");
    assert_eq!(canon("!!x"), "(!(!x))");
    assert_eq!(canon("0x10"), "16");
    let built = Expr::Binary(BinOp::Sub, var("a"), int(-5));
    assert_eq!(built.to_canonical(), "(a - (-5))");
    assert_eq!(
        eval(&parse(&built.to_canonical()).unwrap(), &vars(&[("a", 1)])),
        eval(&built, &vars(&[("a", 1)]))
    );
}

#[test]
fn should_break_truthiness() {
    let v = vars(&[("hits", 3), ("ptr", 0), ("neg", -7)]);
    assert_eq!(should_break("hits", &v), Ok(true));
    assert_eq!(should_break("ptr", &v), Ok(false));
    assert_eq!(should_break("neg", &v), Ok(true));
    assert_eq!(should_break("hits == 3", &v), Ok(true));
    assert_eq!(should_break("hits % 2 == 0", &v), Ok(false));
    assert_eq!(should_break("hits & 2", &v), Ok(true));
    assert_eq!(should_break("!ptr", &v), Ok(true));
    assert_eq!(should_break("-9223372036854775808", &v), Ok(true));
    assert_eq!(
        should_break("nope", &v),
        Err(CondError::UnknownVar("nope".into()))
    );
    assert!(matches!(should_break("", &v), Err(CondError::Parse { .. })));
}

#[test]
fn errors_display_and_never_panic_on_junk() {
    assert_eq!(
        CondError::Lex { pos: 3 }.to_string(),
        "invalid token at byte 3"
    );
    assert_eq!(CondError::DivByZero.to_string(), "division by zero");
    let long_literal = "9".repeat(100);
    let junk = [
        "((((",
        "))))",
        "&&&&",
        "<<>>",
        "0x0x0",
        "1___",
        "a..b..",
        "--",
        "!~-",
        "\u{0}",
        "1<<<2",
        "1 === 2",
        "a ||| b",
        &long_literal,
    ];
    let empty = BTreeMap::new();
    for src in junk {
        // Only checks that no panic occurs; any Ok/Err is acceptable here.
        let _ = should_break(src, &empty);
    }
    assert_eq!(ev("1___"), Ok(1));
    assert_eq!(ev_with("a..b..", &[("a..b..", 9)]), Ok(9));
    assert!(matches!(
        parse("1<<<2"),
        Err(CondError::Parse { pos: 3, .. })
    ));
    assert!(matches!(parse("1 === 2"), Err(CondError::Lex { pos: 4 })));
    assert_eq!(parse(&long_literal), Err(CondError::Overflow));
    assert_eq!(parse("0x_1"), Err(CondError::Lex { pos: 2 }));
}
