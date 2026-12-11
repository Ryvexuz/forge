use code_editor::{
    CaptureKind, CstDocument, CstEdit, FoldKind, SyntaxLanguage, TextBuffer,
};

#[test]
fn incremental_tree_edit_matches_full_parse_on_desktop_studio_lib() {
    let src = include_str!("../../../../host/desktop-studio/src/lib.rs").replace("\r\n", "\n");
    let mut buf = TextBuffer::from_str(&src);

    let mut inc = CstDocument::new(SyntaxLanguage::Rust).unwrap();
    inc.parse_full(&buf).unwrap();
    assert!(!inc.has_errors(), "desktop-studio/src/lib.rs should parse without CST errors");

    // Apply several realistic single-keystroke & multi-line edits and verify exact CST equivalence.
    let edits = [
        (src.find("pub ").unwrap_or(0), "", "// edited header\n"),
        (buf.len_bytes() / 2, "", "\nfn probe_incremental_fn(a: i32) -> i32 { a + 1 }\n"),
        (buf.len_bytes() / 2 + 25, "probe_incremental_fn", "probe_renamed_fn"),
    ];

    for (pos, find_str, insert_str) in edits {
        let range = if find_str.is_empty() {
            pos..pos
        } else {
            let text_now = buf.to_text();
            let idx = text_now.find(find_str).unwrap();
            idx..idx + find_str.len()
        };
        let cst_edit = CstEdit::from_replace(&buf, range.clone(), insert_str).unwrap();
        buf.replace(range, insert_str).unwrap();
        inc.apply_edit(&buf, cst_edit).unwrap();

        let mut fresh = CstDocument::new(SyntaxLanguage::Rust).unwrap();
        fresh.parse_full(&buf).unwrap();

        assert_eq!(
            inc.tree().unwrap().root_node().to_sexp(),
            fresh.tree().unwrap().root_node().to_sexp(),
            "incremental Tree::edit CST must match fresh parse"
        );
        assert_eq!(inc.fold_ranges(), fresh.fold_ranges());
    }
}

#[test]
fn syntax_error_recovery_preserves_downstream_folds_and_highlights() {
    let broken_rust = r#"
fn broken_in_progress(x: i32 {
    let incomplete = 
}

pub struct HealthyStruct {
    pub value: f64,
}

pub fn healthy_after(v: f64) -> f64 {
    let res = helper_call(v);
    res
}
"#;
    let buf = TextBuffer::from_str(broken_rust);
    let mut doc = CstDocument::new(SyntaxLanguage::Rust).unwrap();
    doc.parse_full(&buf).unwrap();

    assert!(doc.has_errors());
    let errors = doc.collect_errors(16);
    assert!(!errors.is_empty(), "expected recovered syntax error span");

    let folds = doc.fold_ranges();
    let healthy_fn_offset = broken_rust.find("pub fn healthy_after").unwrap();
    assert!(
        folds
            .iter()
            .any(|f| f.kind == FoldKind::TypeDecl && f.start_byte < healthy_fn_offset),
        "HealthyStruct fold should be recovered despite earlier syntax error"
    );
    assert!(
        folds
            .iter()
            .any(|f| f.kind == FoldKind::Function && f.start_byte >= healthy_fn_offset),
        "healthy_after fold should be recovered despite earlier syntax error"
    );

    let spans = doc
        .highlight_range(&buf, healthy_fn_offset, buf.len_bytes())
        .unwrap();
    let helper_start = broken_rust.find("helper_call").unwrap();
    assert!(
        spans
            .iter()
            .any(|s| s.start == helper_start && s.kind == CaptureKind::Function),
        "expected helper_call highlighted as Function after syntax error recovery"
    );
}

#[test]
fn python_and_json_cst_highlights_and_folds_work_incrementally() {
    let py_src = "class Engine:\n    def step(self, x):\n        return compute(x)\n";
    let mut py_buf = TextBuffer::from_str(py_src);
    let mut py_doc = CstDocument::new(SyntaxLanguage::Python).unwrap();
    py_doc.parse_full(&py_buf).unwrap();
    assert!(!py_doc.has_errors());
    assert!(py_doc.fold_ranges().iter().any(|f| f.kind == FoldKind::TypeDecl));
    assert!(py_doc.fold_ranges().iter().any(|f| f.kind == FoldKind::Function));

    let py_spans = py_doc.highlight_range(&py_buf, 0, py_buf.len_bytes()).unwrap();
    let cls_pos = py_src.find("Engine").unwrap();
    let fn_pos = py_src.find("compute").unwrap();
    assert!(py_spans.iter().any(|s| s.start == cls_pos && s.kind == CaptureKind::Type));
    assert!(py_spans.iter().any(|s| s.start == fn_pos && s.kind == CaptureKind::Function));

    let py_end = py_buf.len_bytes();
    py_doc
        .apply_edit_and_replace(&mut py_buf, py_end..py_end, "\n# tail\n")
        .unwrap();
    assert!(!py_doc.has_errors());

    let json_src = "{\n  \"render\": {\n    \"width\": 1920,\n    \"hdr\": true\n  }\n}\n";
    let json_buf = TextBuffer::from_str(json_src);
    let mut json_doc = CstDocument::new(SyntaxLanguage::Json).unwrap();
    json_doc.parse_full(&json_buf).unwrap();
    assert!(!json_doc.has_errors());
    assert!(json_doc.fold_ranges().len() >= 2);
    let json_spans = json_doc
        .highlight_range(&json_buf, 0, json_buf.len_bytes())
        .unwrap();
    assert!(json_spans.iter().any(|s| s.kind == CaptureKind::Attribute));
    assert!(json_spans.iter().any(|s| s.kind == CaptureKind::Number));
    assert!(json_spans.iter().any(|s| s.kind == CaptureKind::Boolean));
}
