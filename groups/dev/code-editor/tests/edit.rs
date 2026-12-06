use code_editor::{CursorSet, Document, EditOp, EditorConfig, EditorError, Selection};

#[test]
fn multicursor_atomic_reference_and_undo() {
    let cfg = EditorConfig::default();

    // 1. Normalization policy: duplicate carets, overlapping, reversed selections
    let normalized = CursorSet::normalize(&[
        Selection::new(10, 5), // reversed [5..10)
        Selection::caret(2),
        Selection::new(7, 12), // overlaps [5..10) -> [5..12)
        Selection::caret(2),   // duplicate caret
        Selection::new(12, 14), // adjacent [12..14) stays distinct
    ]);
    assert_eq!(
        normalized,
        vec![
            Selection::caret(2),
            Selection::new(5, 12),
            Selection::new(12, 14),
        ]
    );

    // Negative control: un-normalized overlapping ops MUST be rejected atomically!
    let mut doc = Document::from_str_with_config("hello world!", &cfg);
    let rev0 = doc.revision();
    let before_text = doc.buffer().to_text();
    let before_cursors = doc.cursors().to_vec();
    let err = doc.apply_edits(
        &[EditOp::new(1..5, "X"), EditOp::new(3..7, "Y")],
        None,
    );
    assert!(matches!(err, Err(EditorError::InvalidRange { .. })));
    assert_eq!(doc.revision(), rev0);
    assert_eq!(doc.buffer().to_text(), before_text);
    assert_eq!(doc.cursors(), before_cursors.as_slice());

    // 2. Handwritten multi-cursor golden: reversed selection, multi-line, EOF caret, paste, undo/redo
    let mut doc = Document::from_str_with_config("alpha\nbeta\ngamma", &cfg);
    // Cursors: reversed "alpha" (5..0), multi-line "a\ng" (9..12), EOF caret (16)
    doc.set_cursors(vec![
        Selection::new(5, 0),
        Selection::new(9, 12),
        Selection::caret(16),
    ])
    .unwrap();
    let rev1 = doc.insert_at_cursors("X").unwrap();
    assert_eq!(rev1, 1);
    // "alpha" -> "X" (len 1)
    // "\nbet" (4 bytes) -> "X\nbetXammaX"
    assert_eq!(doc.buffer().to_text(), "X\nbetXammaX");
    assert_eq!(
        doc.cursors(),
        &[
            Selection::caret(1),
            Selection::caret(6),
            Selection::caret(11),
        ]
    );

    // Second gesture: multi-cursor delete
    let rev2 = doc.delete_at_cursors().unwrap();
    assert_eq!(rev2, 2);
    assert_eq!(doc.buffer().to_text(), "\nbetamma");
    assert_eq!(
        doc.cursors(),
        &[
            Selection::caret(0),
            Selection::caret(4),
            Selection::caret(8),
        ]
    );

    // Undo second gesture -> exact restoration of rev1 bytes & cursors, revision increments!
    let rev3 = doc.undo().unwrap();
    assert_eq!(rev3, 3);
    assert_eq!(doc.buffer().to_text(), "X\nbetXammaX");
    assert_eq!(
        doc.cursors(),
        &[
            Selection::caret(1),
            Selection::caret(6),
            Selection::caret(11),
        ]
    );

    // Undo first gesture -> exact restoration of initial bytes & original reversed/EOF cursors!
    let rev4 = doc.undo().unwrap();
    assert_eq!(rev4, 4);
    assert_eq!(doc.buffer().to_text(), "alpha\nbeta\ngamma");
    assert_eq!(
        doc.cursors(),
        &[
            Selection::new(5, 0),
            Selection::new(9, 12),
            Selection::caret(16),
        ]
    );

    // Undo on empty stack fails cleanly
    assert!(matches!(doc.undo(), Err(EditorError::NoTransactionToUndo)));

    // Redo restores rev1
    let rev5 = doc.redo().unwrap();
    assert_eq!(rev5, 5);
    assert_eq!(doc.buffer().to_text(), "X\nbetXammaX");
    assert_eq!(
        doc.cursors(),
        &[
            Selection::caret(1),
            Selection::caret(6),
            Selection::caret(11),
        ]
    );

    // 3. Atomic rejection on mid-UTF-8 post_cursor / out-of-bounds / limit breaches
    let mut utf8_doc = Document::from_str_with_config("🦀abc", &cfg);
    utf8_doc.set_cursors(vec![Selection::caret(4)]).unwrap();
    let r = utf8_doc.revision();

    // Non-char boundary op
    assert!(matches!(
        utf8_doc.apply_edits(&[EditOp::new(1..4, "x")], None),
        Err(EditorError::InvalidUtf8Boundary(1))
    ));
    assert_eq!(utf8_doc.revision(), r);
    assert_eq!(utf8_doc.buffer().to_text(), "🦀abc");

    // Valid op but invalid post_cursor (splits '🦀' at byte 2)
    assert!(matches!(
        utf8_doc.apply_edits(
            &[EditOp::new(4..5, "z")],
            Some(vec![Selection::caret(2)])
        ),
        Err(EditorError::InvalidUtf8Boundary(2))
    ));
    assert_eq!(utf8_doc.revision(), r);
    assert_eq!(utf8_doc.buffer().to_text(), "🦀abc");
    assert_eq!(utf8_doc.cursors(), &[Selection::caret(4)]);

    // Configured cursor & insert size caps
    let mut small_cfg = cfg.clone();
    small_cfg.max_cursors = 2;
    small_cfg.max_insert_bytes = 5;
    let mut capped = Document::from_str_with_config("abcdef", &small_cfg);
    assert!(matches!(
        capped.apply_edits(
            &[
                EditOp::new(0..1, "a"),
                EditOp::new(2..3, "b"),
                EditOp::new(4..5, "c"),
            ],
            None
        ),
        Err(EditorError::TooManyCursors { count: 3, max: 2 })
    ));
    assert!(matches!(
        capped.apply_edits(&[EditOp::new(0..1, "123456")], None),
        Err(EditorError::InsertTooLarge { bytes: 6, max: 5 })
    ));
    assert_eq!(capped.buffer().to_text(), "abcdef");
    assert_eq!(capped.revision(), 0);
}
