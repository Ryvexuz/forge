use text::doc::{Document, expected_seeded_line};

#[test]
fn doc_index_line_offsets() {
    let text = "first line\nsecond line\r\nthird line\n";
    let doc = Document::from_text(text);
    assert_eq!(doc.line_count(), 3);
    assert_eq!(doc.line_str(0), Some("first line"));
    assert_eq!(doc.line_str(1), Some("second line"));
    assert_eq!(doc.line_str(2), Some("third line"));
    assert_eq!(doc.line_str(3), None);
}

#[test]
fn doc_seeded_readback_matches_generator() {
    let doc = Document::generate_seeded(5000, 42);
    assert_eq!(doc.line_count(), 5000);
    for idx in [0, 1, 999, 1000, 2500, 4999] {
        assert_eq!(doc.line_str(idx), Some(expected_seeded_line(idx, 42).as_str()));
    }
}
