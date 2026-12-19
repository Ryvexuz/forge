use reflect::diff::{DiffError, Edit, apply, diff};
use reflect::value::Value;

fn assert_bits_eq(left: &Value, right: &Value) {
    match (left, right) {
        (Value::Bool(a), Value::Bool(b)) => assert_eq!(a, b),
        (Value::I64(a), Value::I64(b)) => assert_eq!(a, b),
        (Value::U64(a), Value::U64(b)) => assert_eq!(a, b),
        (Value::F64(a), Value::F64(b)) => {
            assert_eq!(a.to_bits(), b.to_bits(), "f64 bits differ: {a} vs {b}");
        }
        (Value::Text(a), Value::Text(b)) => assert_eq!(a, b),
        (Value::Enum(a), Value::Enum(b)) => assert_eq!(a, b),
        (Value::Option(a), Value::Option(b)) => match (a, b) {
            (None, None) => {}
            (Some(x), Some(y)) => assert_bits_eq(x, y),
            _ => panic!("option mismatch: {left:?} vs {right:?}"),
        },
        (Value::List(a), Value::List(b)) => {
            assert_eq!(a.len(), b.len(), "list len mismatch");
            for (x, y) in a.iter().zip(b.iter()) {
                assert_bits_eq(x, y);
            }
        }
        (Value::Struct(a), Value::Struct(b)) => {
            assert_eq!(a.len(), b.len(), "struct len mismatch");
            for (x, y) in a.iter().zip(b.iter()) {
                assert_bits_eq(x, y);
            }
        }
        _ => panic!("value kind mismatch: {left:?} vs {right:?}"),
    }
}

fn roundtrip(old: Value, new: Value, max_depth: usize) -> Vec<Edit> {
    let edits = diff(&old, &new, max_depth).expect("diff should succeed");
    let applied = apply(&old, &edits).expect("apply should succeed");
    assert_bits_eq(&applied, &new);
    edits
}

#[test]
fn equal_scalars_give_empty_diff() {
    let cases = [
        Value::Bool(true),
        Value::I64(-42),
        Value::U64(99),
        Value::F64(3.25),
        Value::Text("hello".into()),
        Value::Enum("Idle".into()),
    ];
    for value in cases {
        assert_eq!(diff(&value, &value, 0), Ok(vec![]));
    }
}

#[test]
fn equal_containers_give_empty_diff() {
    let value = Value::Struct(vec![
        Value::List(vec![Value::I64(1), Value::I64(2)]),
        Value::Option(Some(Box::new(Value::Text("ok".into())))),
        Value::Option(None),
        Value::Struct(vec![]),
        Value::List(vec![]),
    ]);
    assert_eq!(diff(&value, &value, 8), Ok(vec![]));
}

#[test]
fn scalar_replace_produces_root_edit() {
    let old = Value::I64(10);
    let new = Value::I64(20);
    assert_eq!(
        diff(&old, &new, 0),
        Ok(vec![Edit::Replace {
            path: vec![],
            old,
            new,
        }])
    );
}

#[test]
fn kind_mismatch_becomes_replace() {
    let old = Value::I64(1);
    let new = Value::U64(1);
    assert_eq!(
        diff(&old, &new, 0),
        Ok(vec![Edit::Replace {
            path: vec![],
            old: old.clone(),
            new: new.clone(),
        }])
    );
    assert_eq!(apply(&old, &diff(&old, &new, 0).unwrap()), Ok(new));
}

#[test]
fn nested_struct_field_diff_uses_field_path() {
    let old = Value::Struct(vec![
        Value::Bool(true),
        Value::Struct(vec![Value::Text("a".into()), Value::F64(1.0)]),
    ]);
    let new = Value::Struct(vec![
        Value::Bool(true),
        Value::Struct(vec![Value::Text("a".into()), Value::F64(2.5)]),
    ]);
    let edits = roundtrip(old, new, 8);
    assert_eq!(
        edits,
        vec![Edit::Replace {
            path: vec![1, 1],
            old: Value::F64(1.0),
            new: Value::F64(2.5),
        }]
    );
}

#[test]
fn struct_with_different_field_count_replaces_whole_struct() {
    let old = Value::Struct(vec![Value::I64(1)]);
    let new = Value::Struct(vec![Value::I64(1), Value::I64(2)]);
    let edits = roundtrip(old.clone(), new.clone(), 4);
    assert_eq!(
        edits,
        vec![Edit::Replace {
            path: vec![],
            old,
            new
        }]
    );
}

#[test]
fn list_insert_trims_prefix_and_suffix() {
    let old = Value::List(vec![Value::I64(1), Value::I64(4)]);
    let new = Value::List(vec![
        Value::I64(1),
        Value::I64(2),
        Value::I64(3),
        Value::I64(4),
    ]);
    let edits = roundtrip(old, new, 4);
    assert_eq!(
        edits,
        vec![
            Edit::ListInsert {
                path: vec![],
                index: 1,
                value: Value::I64(2),
            },
            Edit::ListInsert {
                path: vec![],
                index: 2,
                value: Value::I64(3),
            },
        ]
    );
}

#[test]
fn list_remove_trims_prefix_and_suffix() {
    let old = Value::List(vec![
        Value::I64(1),
        Value::I64(2),
        Value::I64(3),
        Value::I64(4),
    ]);
    let new = Value::List(vec![Value::I64(1), Value::I64(4)]);
    let edits = roundtrip(old, new, 4);
    assert_eq!(
        edits,
        vec![
            Edit::ListRemove {
                path: vec![],
                index: 2,
                old: Value::I64(3),
            },
            Edit::ListRemove {
                path: vec![],
                index: 1,
                old: Value::I64(2),
            },
        ]
    );
}

#[test]
fn list_middle_change_removes_then_inserts() {
    let old = Value::List(vec![
        Value::I64(1),
        Value::I64(2),
        Value::I64(3),
        Value::I64(5),
    ]);
    let new = Value::List(vec![Value::I64(1), Value::I64(9), Value::I64(5)]);
    let edits = roundtrip(old, new, 4);
    assert_eq!(
        edits,
        vec![
            Edit::ListRemove {
                path: vec![],
                index: 2,
                old: Value::I64(3),
            },
            Edit::ListRemove {
                path: vec![],
                index: 1,
                old: Value::I64(2),
            },
            Edit::ListInsert {
                path: vec![],
                index: 1,
                value: Value::I64(9),
            },
        ]
    );
}

#[test]
fn list_duplicate_elements_do_not_overlap_trim() {
    let old = Value::List(vec![Value::I64(7), Value::I64(7)]);
    let new = Value::List(vec![Value::I64(7), Value::I64(7), Value::I64(7)]);
    let edits = roundtrip(old, new, 4);
    assert_eq!(
        edits,
        vec![Edit::ListInsert {
            path: vec![],
            index: 2,
            value: Value::I64(7),
        }]
    );

    let old2 = Value::List(vec![Value::I64(7), Value::I64(7), Value::I64(7)]);
    let new2 = Value::List(vec![Value::I64(7), Value::I64(7)]);
    let edits2 = roundtrip(old2, new2, 4);
    assert_eq!(
        edits2,
        vec![Edit::ListRemove {
            path: vec![],
            index: 2,
            old: Value::I64(7),
        }]
    );
}

#[test]
fn nan_equals_nan_same_bits() {
    let a = Value::F64(f64::NAN);
    let b = Value::F64(f64::NAN);
    assert_eq!(diff(&a, &b, 0), Ok(vec![]));

    let replace = [Edit::Replace {
        path: vec![],
        old: Value::F64(f64::NAN),
        new: Value::F64(1.0),
    }];
    assert_eq!(apply(&a, &replace), Ok(Value::F64(1.0)));
}

#[test]
fn signed_zero_differs_in_diff_and_apply() {
    let neg = Value::F64(-0.0);
    let pos = Value::F64(0.0);
    let edits = diff(&neg, &pos, 0).expect("diff should succeed");
    assert_eq!(edits.len(), 1);
    let applied = apply(&neg, &edits).expect("apply should succeed");
    assert_bits_eq(&applied, &pos);

    assert_eq!(apply(&pos, &edits), Err(DiffError::OldMismatch(vec![])));
}

#[test]
fn distinct_nan_payloads_differ() {
    let a = Value::F64(f64::from_bits(0x7ff8_0000_0000_0001));
    let b = Value::F64(f64::from_bits(0x7ff8_0000_0000_0002));
    let edits = roundtrip(a, b, 0);
    assert_eq!(edits.len(), 1);
}

#[test]
fn depth_limit_rejects_deep_struct_and_allows_exact_boundary() {
    let old = Value::Struct(vec![Value::Struct(vec![Value::I64(1)])]);
    let new = Value::Struct(vec![Value::Struct(vec![Value::I64(2)])]);
    assert_eq!(diff(&old, &new, 1), Err(DiffError::DepthExceeded(1)));
    assert!(diff(&old, &new, 2).is_ok());
}

#[test]
fn depth_limit_rejects_deep_list_and_option() {
    let deep_list = Value::List(vec![Value::List(vec![Value::I64(1)])]);
    assert_eq!(
        diff(&deep_list, &deep_list, 1),
        Err(DiffError::DepthExceeded(1))
    );
    assert_eq!(diff(&deep_list, &deep_list, 2), Ok(vec![]));

    let deep_opt = Value::Option(Some(Box::new(Value::Option(Some(Box::new(Value::I64(1)))))));
    assert_eq!(
        diff(&deep_opt, &deep_opt, 1),
        Err(DiffError::DepthExceeded(1))
    );
    assert_eq!(diff(&deep_opt, &deep_opt, 2), Ok(vec![]));
}

#[test]
fn depth_limit_protects_against_very_deep_nesting() {
    let mut a = Value::I64(0);
    let mut b = Value::I64(1);
    for _ in 0..512 {
        a = Value::Struct(vec![a]);
        b = Value::Struct(vec![b]);
    }
    assert_eq!(diff(&a, &b, 64), Err(DiffError::DepthExceeded(64)));
}

#[test]
fn stale_base_returns_old_mismatch_on_replace() {
    let old = Value::Struct(vec![Value::I64(1)]);
    let new = Value::Struct(vec![Value::I64(2)]);
    let edits = diff(&old, &new, 4).unwrap();
    let stale = Value::Struct(vec![Value::I64(99)]);
    assert_eq!(apply(&stale, &edits), Err(DiffError::OldMismatch(vec![0])));
}

#[test]
fn stale_base_returns_old_mismatch_on_list_remove() {
    let old = Value::Struct(vec![Value::List(vec![Value::I64(1), Value::I64(2)])]);
    let new = Value::Struct(vec![Value::List(vec![Value::I64(1)])]);
    let edits = diff(&old, &new, 4).unwrap();
    let stale = Value::Struct(vec![Value::List(vec![Value::I64(1), Value::I64(9)])]);
    assert_eq!(apply(&stale, &edits), Err(DiffError::OldMismatch(vec![0])));
}

#[test]
fn bad_path_is_rejected() {
    let edit_scalar = Edit::Replace {
        path: vec![0],
        old: Value::I64(1),
        new: Value::I64(2),
    };
    assert_eq!(
        apply(&Value::I64(1), &[edit_scalar]),
        Err(DiffError::BadPath(vec![0]))
    );

    let edit_oob = Edit::Replace {
        path: vec![3],
        old: Value::I64(1),
        new: Value::I64(2),
    };
    assert_eq!(
        apply(&Value::Struct(vec![Value::I64(1)]), &[edit_oob]),
        Err(DiffError::BadPath(vec![3]))
    );

    let edit_opt = Edit::Replace {
        path: vec![0],
        old: Value::I64(1),
        new: Value::I64(2),
    };
    assert_eq!(
        apply(&Value::Option(Some(Box::new(Value::I64(1)))), &[edit_opt]),
        Err(DiffError::BadPath(vec![0]))
    );

    let insert_non_list = Edit::ListInsert {
        path: vec![0],
        index: 0,
        value: Value::I64(1),
    };
    assert_eq!(
        apply(&Value::Struct(vec![Value::I64(1)]), &[insert_non_list]),
        Err(DiffError::BadPath(vec![0]))
    );

    let remove_non_list = Edit::ListRemove {
        path: vec![],
        index: 0,
        old: Value::I64(1),
    };
    assert_eq!(
        apply(&Value::I64(1), &[remove_non_list]),
        Err(DiffError::BadPath(vec![]))
    );
}

#[test]
fn list_index_out_of_range_is_rejected() {
    let base = Value::List(vec![Value::I64(1)]);
    assert_eq!(
        apply(
            &base,
            &[Edit::ListInsert {
                path: vec![],
                index: 2,
                value: Value::I64(9),
            }],
        ),
        Err(DiffError::IndexOutOfRange { len: 1, index: 2 })
    );
    assert_eq!(
        apply(
            &base,
            &[Edit::ListRemove {
                path: vec![],
                index: 1,
                old: Value::I64(1),
            }],
        ),
        Err(DiffError::IndexOutOfRange { len: 1, index: 1 })
    );
    assert_eq!(
        apply(
            &Value::List(vec![]),
            &[Edit::ListRemove {
                path: vec![],
                index: 0,
                old: Value::I64(0),
            }],
        ),
        Err(DiffError::IndexOutOfRange { len: 0, index: 0 })
    );
}

#[test]
fn apply_empty_edits_clones_base() {
    let base = Value::Struct(vec![Value::Text("keep".into()), Value::F64(-0.0)]);
    let applied = apply(&base, &[]).unwrap();
    assert_bits_eq(&applied, &base);
}

#[test]
fn diff_error_display_messages_are_non_empty() {
    let errors = [
        DiffError::DepthExceeded(8),
        DiffError::BadPath(vec![1, 2]),
        DiffError::OldMismatch(vec![0]),
        DiffError::IndexOutOfRange { len: 2, index: 5 },
    ];
    for err in errors {
        assert!(!err.to_string().is_empty());
    }
}

#[test]
fn roundtrip_pair_01_bool_and_enum() {
    roundtrip(
        Value::Struct(vec![Value::Bool(false), Value::Enum("Stopped".into())]),
        Value::Struct(vec![Value::Bool(true), Value::Enum("Running".into())]),
        8,
    );
}

#[test]
fn roundtrip_pair_02_text_and_integers() {
    roundtrip(
        Value::Struct(vec![
            Value::Text("alpha".into()),
            Value::I64(-10),
            Value::U64(0),
        ]),
        Value::Struct(vec![
            Value::Text("beta".into()),
            Value::I64(i64::MAX),
            Value::U64(u64::MAX),
        ]),
        8,
    );
}

#[test]
fn roundtrip_pair_03_empty_to_populated_list() {
    roundtrip(
        Value::List(vec![]),
        Value::List(vec![Value::Text("x".into()), Value::Text("y".into())]),
        8,
    );
}

#[test]
fn roundtrip_pair_04_populated_to_empty_list() {
    roundtrip(
        Value::List(vec![Value::Bool(true), Value::Bool(false)]),
        Value::List(vec![]),
        8,
    );
}

#[test]
fn roundtrip_pair_05_option_transitions() {
    roundtrip(
        Value::Struct(vec![
            Value::Option(None),
            Value::Option(Some(Box::new(Value::I64(1)))),
            Value::Option(Some(Box::new(Value::Text("old".into())))),
            Value::Option(None),
        ]),
        Value::Struct(vec![
            Value::Option(Some(Box::new(Value::I64(42)))),
            Value::Option(None),
            Value::Option(Some(Box::new(Value::Text("new".into())))),
            Value::Option(None),
        ]),
        8,
    );
}

#[test]
fn roundtrip_pair_06_nested_struct_with_lists() {
    roundtrip(
        Value::Struct(vec![
            Value::Text("scene".into()),
            Value::Struct(vec![
                Value::List(vec![Value::F64(0.0), Value::F64(1.0), Value::F64(2.0)]),
                Value::List(vec![Value::Enum("Lit".into())]),
            ]),
        ]),
        Value::Struct(vec![
            Value::Text("scene".into()),
            Value::Struct(vec![
                Value::List(vec![
                    Value::F64(-0.0),
                    Value::F64(1.5),
                    Value::F64(2.0),
                    Value::F64(3.0),
                ]),
                Value::List(vec![
                    Value::Enum("Lit".into()),
                    Value::Enum("Shadow".into()),
                ]),
            ]),
        ]),
        8,
    );
}

#[test]
fn roundtrip_pair_07_list_of_structs() {
    roundtrip(
        Value::List(vec![
            Value::Struct(vec![Value::U64(1), Value::Text("a".into())]),
            Value::Struct(vec![Value::U64(2), Value::Text("b".into())]),
            Value::Struct(vec![Value::U64(3), Value::Text("c".into())]),
        ]),
        Value::List(vec![
            Value::Struct(vec![Value::U64(1), Value::Text("a".into())]),
            Value::Struct(vec![Value::U64(2), Value::Text("B".into())]),
            Value::Struct(vec![Value::U64(4), Value::Text("d".into())]),
            Value::Struct(vec![Value::U64(3), Value::Text("c".into())]),
        ]),
        8,
    );
}

#[test]
fn roundtrip_pair_08_kind_changes_across_fields() {
    roundtrip(
        Value::Struct(vec![
            Value::I64(1),
            Value::List(vec![Value::Bool(true)]),
            Value::Struct(vec![Value::F64(1.0)]),
        ]),
        Value::Struct(vec![
            Value::Text("one".into()),
            Value::Enum("Flagged".into()),
            Value::Option(Some(Box::new(Value::F64(1.0)))),
        ]),
        8,
    );
}

#[test]
fn roundtrip_pair_09_special_floats() {
    roundtrip(
        Value::List(vec![
            Value::F64(f64::NAN),
            Value::F64(f64::INFINITY),
            Value::F64(-0.0),
            Value::F64(0.0),
        ]),
        Value::List(vec![
            Value::F64(f64::NAN),
            Value::F64(f64::NEG_INFINITY),
            Value::F64(0.0),
            Value::F64(-0.0),
        ]),
        8,
    );
}

#[test]
fn roundtrip_pair_10_struct_arity_change_inside_parent() {
    roundtrip(
        Value::Struct(vec![
            Value::Text("header".into()),
            Value::Struct(vec![Value::I64(1), Value::I64(2)]),
            Value::Bool(true),
        ]),
        Value::Struct(vec![
            Value::Text("header".into()),
            Value::Struct(vec![Value::I64(1), Value::I64(2), Value::I64(3)]),
            Value::Bool(false),
        ]),
        8,
    );
}
