#[path = "../src/script_lexer.rs"]
mod script_lexer;

use script_lexer::{LexError, tokenize};

fn ok(line: &str) -> Vec<String> {
    tokenize(line).unwrap_or_else(|e| panic!("{line}: {e}"))
}

#[test]
fn splits_on_any_whitespace() {
    assert_eq!(
        ok("  set_nodegraph\t0.5   1.0 \r"),
        ["set_nodegraph", "0.5", "1.0"]
    );
}

#[test]
fn quotes_keep_spaces() {
    assert_eq!(
        ok(r#"load_session "path with spaces/foo.dem""#),
        ["load_session", "path with spaces/foo.dem"]
    );
    assert_eq!(
        ok("load_session 'path with spaces' \"a 'b'\" 'c \"d\"'"),
        ["load_session", "path with spaces", "a 'b'", "c \"d\""]
    );
    assert_eq!(ok(r#"a "" '' b"#), ["a", "", "", "b"]);
}

#[test]
fn quotes_inside_a_token_are_literal() {
    assert_eq!(
        ok(r#"build_level a driver's track name="x""#),
        ["build_level", "a", "driver's", "track", "name=\"x\""]
    );
}

#[test]
fn windows_paths_are_preserved() {
    for path in [
        r"C:\Users\foo\bar.dem",
        r"C:\temp\out.png",
        r"\\server\share\a.dem",
        r"C:\new\\dir",
    ] {
        assert_eq!(ok(&format!("save_session {path}")), ["save_session", path]);
        for quote in ['"', '\''] {
            assert_eq!(ok(&format!("save_session {quote}{path}{quote}"))[1], path);
        }
    }
    assert_eq!(
        ok(r#"load_session "C:\Users\Name With Space\file.dem""#),
        ["load_session", r"C:\Users\Name With Space\file.dem"]
    );
}

#[test]
fn backslashes_before_a_double_quote_escape() {
    assert_eq!(ok(r#""say \"hi\"""#), [r#"say "hi""#]);
    assert_eq!(ok(r#""C:\dir\\" next"#), [r"C:\dir\", "next"]);
    assert_eq!(ok(r#""a\\\"b""#), [r#"a\"b"#]);
    assert_eq!(ok(r"'C:\dir\' next"), [r"C:\dir\", "next"]);
}

#[test]
fn comments_and_blank_lines() {
    for line in ["", "   \t ", "# comment", "   # it's \"unclosed"] {
        assert!(ok(line).is_empty(), "{line:?}");
    }
    assert_eq!(ok("study_play # go's"), ["study_play"]);
    assert_eq!(
        ok(r##"focus_asset asset://a#b "# not a comment""##),
        ["focus_asset", "asset://a#b", "# not a comment"]
    );
}

#[test]
fn unterminated_quotes_are_errors() {
    for (line, quote, column) in [
        (r#"load_session "a b"#, '"', 14),
        ("é 'x", '\'', 3),
        (r#""C:\dir\""#, '"', 1),
    ] {
        let error = tokenize(line).unwrap_err();
        assert_eq!(
            error,
            LexError::UnterminatedQuote { quote, column },
            "{line}"
        );
        assert!(error.to_string().contains("unterminated"));
    }
}

#[test]
fn text_after_a_closing_quote_is_an_error() {
    let error = tokenize(r#"a "b"c"#).unwrap_err();
    assert_eq!(error, LexError::TextAfterQuote { column: 6 });
    assert!(error.to_string().contains("column 6"));
}
