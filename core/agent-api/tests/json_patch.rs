use agent_api::json_patch::{PatchError, PatchOp, apply_op, apply_patch, json_equal, parse_patch};
use agent_api::json_pointer::{JsonPointer, PointerError};
use agent_api::{JsonValue, parse_json, to_json_canonical};

fn j(s: &str) -> JsonValue {
    parse_json(s).unwrap_or_else(|e| panic!("{s:?} should parse: {e:?}"))
}

fn ptr(p: &str) -> JsonPointer {
    JsonPointer::parse(p).unwrap_or_else(|e| panic!("{p:?} should parse: {e}"))
}

fn run(doc: &str, patch: &str) -> Result<JsonValue, PatchError> {
    let ops = parse_patch(&j(patch))?;
    apply_patch(&j(doc), &ops)
}

fn ok(doc: &str, patch: &str, expected: &str) {
    let out = run(doc, patch).unwrap_or_else(|e| panic!("patch {patch} failed: {e}"));
    assert_eq!(out, j(expected), "patch {patch} on {doc}");
}

fn canon(v: &JsonValue) -> String {
    to_json_canonical(v).expect("canonical serialization")
}

// ---------------------------------------------------------------------------
// RFC 6902 Appendix A
// ---------------------------------------------------------------------------

#[test]
fn a01_add_object_member() {
    ok(
        r#"{"foo":"bar"}"#,
        r#"[{"op":"add","path":"/baz","value":"qux"}]"#,
        r#"{"baz":"qux","foo":"bar"}"#,
    );
}

#[test]
fn a02_add_array_element() {
    ok(
        r#"{"foo":["bar","baz"]}"#,
        r#"[{"op":"add","path":"/foo/1","value":"qux"}]"#,
        r#"{"foo":["bar","qux","baz"]}"#,
    );
}

#[test]
fn a03_remove_object_member() {
    ok(
        r#"{"baz":"qux","foo":"bar"}"#,
        r#"[{"op":"remove","path":"/baz"}]"#,
        r#"{"foo":"bar"}"#,
    );
}

#[test]
fn a04_remove_array_element() {
    ok(
        r#"{"foo":["bar","qux","baz"]}"#,
        r#"[{"op":"remove","path":"/foo/1"}]"#,
        r#"{"foo":["bar","baz"]}"#,
    );
}

#[test]
fn a05_replace_value() {
    ok(
        r#"{"baz":"qux","foo":"bar"}"#,
        r#"[{"op":"replace","path":"/baz","value":"boo"}]"#,
        r#"{"baz":"boo","foo":"bar"}"#,
    );
}

#[test]
fn a06_move_value() {
    ok(
        r#"{"foo":{"bar":"baz","waldo":"fred"},"qux":{"corge":"grault"}}"#,
        r#"[{"op":"move","from":"/foo/waldo","path":"/qux/thud"}]"#,
        r#"{"foo":{"bar":"baz"},"qux":{"corge":"grault","thud":"fred"}}"#,
    );
}

#[test]
fn a07_move_array_element() {
    ok(
        r#"{"foo":["all","grass","cows","eat"]}"#,
        r#"[{"op":"move","from":"/foo/1","path":"/foo/3"}]"#,
        r#"{"foo":["all","cows","eat","grass"]}"#,
    );
}

#[test]
fn a08_test_success() {
    ok(
        r#"{"baz":"qux","foo":["a",2,"c"]}"#,
        r#"[{"op":"test","path":"/baz","value":"qux"},{"op":"test","path":"/foo/1","value":2}]"#,
        r#"{"baz":"qux","foo":["a",2,"c"]}"#,
    );
}

#[test]
fn a09_add_nested_member_object() {
    ok(
        r#"{"foo":"bar"}"#,
        r#"[{"op":"add","path":"/child","value":{"grandchild":{}}}]"#,
        r#"{"foo":"bar","child":{"grandchild":{}}}"#,
    );
}

#[test]
fn a10_ignore_unrecognized_elements() {
    ok(
        r#"{"foo":"bar"}"#,
        r#"[{"op":"add","path":"/baz","value":"qux","xyz":123}]"#,
        r#"{"foo":"bar","baz":"qux"}"#,
    );
}

#[test]
fn a11_test_failure() {
    let err = run(
        r#"{"baz":"qux"}"#,
        r#"[{"op":"test","path":"/baz","value":"bar"}]"#,
    )
    .unwrap_err();
    assert_eq!(err, PatchError::TestFailed("/baz".to_owned()));
}

#[test]
fn a12_add_to_nonexistent_target_errors() {
    let err = run(
        r#"{"foo":"bar"}"#,
        r#"[{"op":"add","path":"/baz/bat","value":"qux"}]"#,
    )
    .unwrap_err();
    assert_eq!(err, PatchError::PathNotFound("/baz".to_owned()));
}

#[test]
fn a13_add_array_value() {
    ok(
        r#"{"foo":["bar"]}"#,
        r#"[{"op":"add","path":"/foo/-","value":["abc","def"]}]"#,
        r#"{"foo":["bar",["abc","def"]]}"#,
    );
}

#[test]
fn a14_escape_ordering() {
    ok(
        r#"{"/":9,"~1":10}"#,
        r#"[{"op":"test","path":"/~01","value":10}]"#,
        r#"{"/":9,"~1":10}"#,
    );
    // `~1` decodes to `/`, so this addresses the "/" member, not "~1".
    ok(
        r#"{"/":9,"~1":10}"#,
        r#"[{"op":"replace","path":"/~1","value":0}]"#,
        r#"{"/":0,"~1":10}"#,
    );
}

#[test]
fn a15_comparing_string_and_number_fails() {
    let err = run(
        r#"{"/":9,"~1":10}"#,
        r#"[{"op":"test","path":"/~01","value":"10"}]"#,
    )
    .unwrap_err();
    assert_eq!(err, PatchError::TestFailed("/~01".to_owned()));
}

#[test]
fn a16_append_with_dash() {
    ok(
        r#"{"foo":[1,2]}"#,
        r#"[{"op":"add","path":"/foo/-","value":3},{"op":"add","path":"/foo/-","value":4}]"#,
        r#"{"foo":[1,2,3,4]}"#,
    );
}

// ---------------------------------------------------------------------------
// Semantics
// ---------------------------------------------------------------------------

#[test]
fn atomic_on_mid_patch_failure() {
    let input = j(r#"{"a":1,"list":[1,2]}"#);
    let ops = parse_patch(&j(r#"[
        {"op":"add","path":"/b","value":2},
        {"op":"remove","path":"/list/0"},
        {"op":"replace","path":"/missing","value":0}
    ]"#))
    .unwrap();
    let before = canon(&input);
    let err = apply_patch(&input, &ops).unwrap_err();
    assert_eq!(err, PatchError::PathNotFound("/missing".to_owned()));
    assert_eq!(canon(&input), before, "input must be untouched");
}

#[test]
fn apply_op_failed_move_leaves_document_unchanged() {
    let mut doc = j(r#"{"a":{"x":1},"b":[1,2]}"#);
    let before = doc.clone();
    // Source exists, but the destination parent does not.
    let op = PatchOp::Move {
        from: ptr("/a/x"),
        path: ptr("/nope/x"),
    };
    assert_eq!(
        apply_op(&mut doc, &op).unwrap_err(),
        PatchError::PathNotFound("/nope".to_owned())
    );
    assert_eq!(doc, before);

    // Array source with an out-of-bounds destination restores the element in place.
    let op = PatchOp::Move {
        from: ptr("/b/0"),
        path: ptr("/b/5"),
    };
    assert!(matches!(
        apply_op(&mut doc, &op).unwrap_err(),
        PatchError::IndexOutOfBounds {
            index: 5,
            len: 1,
            ..
        }
    ));
    assert_eq!(doc, before);
}

#[test]
fn root_add_and_replace_swap_document() {
    ok(
        r#"{"a":1}"#,
        r#"[{"op":"add","path":"","value":[1,2]}]"#,
        "[1,2]",
    );
    ok(
        r#"{"a":1}"#,
        r#"[{"op":"replace","path":"","value":"s"}]"#,
        r#""s""#,
    );
}

#[test]
fn root_remove_rejected() {
    let err = run(r#"{"a":1}"#, r#"[{"op":"remove","path":""}]"#).unwrap_err();
    assert!(matches!(err, PatchError::InvalidOperation(_)), "{err:?}");
}

#[test]
fn add_on_existing_key_replaces() {
    ok(
        r#"{"a":1}"#,
        r#"[{"op":"add","path":"/a","value":{"n":2}}]"#,
        r#"{"a":{"n":2}}"#,
    );
}

#[test]
fn add_at_len_inserts_and_past_len_errors() {
    ok(
        r#"[1,2]"#,
        r#"[{"op":"add","path":"/2","value":3}]"#,
        "[1,2,3]",
    );
    let err = run("[1,2]", r#"[{"op":"add","path":"/3","value":3}]"#).unwrap_err();
    assert_eq!(
        err,
        PatchError::IndexOutOfBounds {
            path: "/3".to_owned(),
            index: 3,
            len: 2
        }
    );
}

#[test]
fn remove_and_replace_index_out_of_bounds() {
    let err = run("[1]", r#"[{"op":"remove","path":"/1"}]"#).unwrap_err();
    assert!(matches!(
        err,
        PatchError::IndexOutOfBounds {
            index: 1,
            len: 1,
            ..
        }
    ));
    let err = run("[1]", r#"[{"op":"replace","path":"/-","value":0}]"#).unwrap_err();
    assert_eq!(err, PatchError::PathNotFound("/-".to_owned()));
    let err = run("[1]", r#"[{"op":"remove","path":"/01"}]"#).unwrap_err();
    assert_eq!(
        err,
        PatchError::Pointer(PointerError::BadIndex("01".to_owned()))
    );
}

#[test]
fn traversing_through_scalar_is_not_a_container() {
    let err = run(r#"{"a":1}"#, r#"[{"op":"add","path":"/a/b","value":0}]"#).unwrap_err();
    assert_eq!(err, PatchError::NotAContainer("/a".to_owned()));
    let err = run(
        r#"{"a":"s"}"#,
        r#"[{"op":"test","path":"/a/b/c","value":0}]"#,
    )
    .unwrap_err();
    assert_eq!(err, PatchError::TestFailed("/a/b/c".to_owned()));
}

#[test]
fn move_into_child_rejected() {
    let err = run(
        r#"{"a":{"b":{}}}"#,
        r#"[{"op":"move","from":"/a","path":"/a/b/c"}]"#,
    )
    .unwrap_err();
    assert_eq!(err, PatchError::MoveIntoChild("/a".to_owned()));
    // Token-wise prefix: /a is not a prefix of /ab.
    ok(
        r#"{"a":1}"#,
        r#"[{"op":"move","from":"/a","path":"/ab"}]"#,
        r#"{"ab":1}"#,
    );
}

#[test]
fn move_to_same_path_is_noop_but_source_must_exist() {
    ok(
        r#"{"a":[1,2]}"#,
        r#"[{"op":"move","from":"/a/1","path":"/a/1"}]"#,
        r#"{"a":[1,2]}"#,
    );
    let err = run(r#"{"a":1}"#, r#"[{"op":"move","from":"/z","path":"/z"}]"#).unwrap_err();
    assert_eq!(err, PatchError::PathNotFound("/z".to_owned()));
}

#[test]
fn copy_deep_clones_independently() {
    let out = run(
        r#"{"src":{"list":[1,{"k":"v"}]}}"#,
        r#"[
            {"op":"copy","from":"/src","path":"/dst"},
            {"op":"replace","path":"/dst/list/1/k","value":"changed"},
            {"op":"add","path":"/src/list/-","value":3}
        ]"#,
    )
    .unwrap();
    assert_eq!(
        out,
        j(r#"{"dst":{"list":[1,{"k":"changed"}]},"src":{"list":[1,{"k":"v"},3]}}"#)
    );
}

#[test]
fn test_numeric_equality_across_int_and_float() {
    ok("[1]", r#"[{"op":"test","path":"/0","value":1.0}]"#, "[1]");
    ok("[2.0]", r#"[{"op":"test","path":"/0","value":2}]"#, "[2.0]");
    assert!(run("[1]", r#"[{"op":"test","path":"/0","value":1.5}]"#).is_err());
    // 2^63 as a float is not i64::MAX even though a saturating cast would say so.
    assert!(!json_equal(
        &JsonValue::Int(i64::MAX),
        &JsonValue::Float(9_223_372_036_854_775_808.0)
    ));
    assert!(json_equal(
        &JsonValue::Int(i64::MIN),
        &JsonValue::Float(-9_223_372_036_854_775_808.0)
    ));
    assert!(!json_equal(
        &JsonValue::Float(f64::NAN),
        &JsonValue::Float(f64::NAN)
    ));
}

#[test]
fn test_structural_equality_ignores_key_order_but_not_array_order() {
    ok(
        r#"{"o":{"a":1,"b":[1,2]}}"#,
        r#"[{"op":"test","path":"/o","value":{"b":[1,2],"a":1}}]"#,
        r#"{"o":{"a":1,"b":[1,2]}}"#,
    );
    assert!(run("[[1,2]]", r#"[{"op":"test","path":"/0","value":[2,1]}]"#).is_err());
    assert!(
        run(
            r#"[{"a":1}]"#,
            r#"[{"op":"test","path":"/0","value":{"a":1,"b":2}}]"#
        )
        .is_err()
    );
    assert!(run("[null]", r#"[{"op":"test","path":"/0","value":false}]"#).is_err());
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn parse_err(patch: &str) -> PatchError {
    parse_patch(&j(patch)).unwrap_err()
}

#[test]
fn parse_rejects_missing_members() {
    for patch in [
        r#"[{"path":"/a","value":1}]"#,
        r#"[{"op":"add","value":1}]"#,
        r#"[{"op":"add","path":"/a"}]"#,
        r#"[{"op":"replace","path":"/a"}]"#,
        r#"[{"op":"test","path":"/a"}]"#,
        r#"[{"op":"move","path":"/a"}]"#,
        r#"[{"op":"copy","path":"/a"}]"#,
        r#"[{"op":7,"path":"/a"}]"#,
        r#"[{"op":"remove","path":1}]"#,
        r#"[{"op":"copy","path":"/a","from":null}]"#,
    ] {
        assert!(
            matches!(parse_err(patch), PatchError::InvalidOperation(_)),
            "{patch} should be rejected"
        );
    }
}

#[test]
fn parse_accepts_null_value_and_reports_bad_pointers() {
    let ops = parse_patch(&j(r#"[{"op":"add","path":"/a","value":null}]"#)).unwrap();
    assert_eq!(
        ops,
        vec![PatchOp::Add {
            path: ptr("/a"),
            value: JsonValue::Null
        }]
    );
    assert_eq!(
        parse_err(r#"[{"op":"remove","path":"a"}]"#),
        PatchError::Pointer(PointerError::MissingLeadingSlash)
    );
    assert_eq!(
        parse_err(r#"[{"op":"move","from":"/~2","path":"/a"}]"#),
        PatchError::Pointer(PointerError::BadEscape { offset: 1 })
    );
}

#[test]
fn parse_rejects_non_array_and_non_object_items_and_unknown_op() {
    assert!(matches!(
        parse_err(r#"{"op":"add","path":"/a","value":1}"#),
        PatchError::InvalidOperation(_)
    ));
    assert!(matches!(parse_err("[1]"), PatchError::InvalidOperation(_)));
    assert!(matches!(
        parse_err(r#"[{"op":"frobnicate","path":"/a"}]"#),
        PatchError::InvalidOperation(_)
    ));
    assert_eq!(parse_patch(&j("[]")).unwrap(), Vec::new());
}

#[test]
fn parse_maps_every_op_and_names_round_trip() {
    let ops = parse_patch(&j(r#"[
        {"op":"add","path":"/a","value":1},
        {"op":"remove","path":"/a"},
        {"op":"replace","path":"/b","value":2},
        {"op":"move","from":"/b","path":"/c"},
        {"op":"copy","from":"/c","path":"/d"},
        {"op":"test","path":"/d","value":2}
    ]"#))
    .unwrap();
    let names: Vec<_> = ops.iter().map(PatchOp::name).collect();
    assert_eq!(names, ["add", "remove", "replace", "move", "copy", "test"]);
    assert_eq!(ops[3].path(), &ptr("/c"));
    let out = apply_patch(&j(r#"{"b":0}"#), &ops).unwrap();
    assert_eq!(out, j(r#"{"c":2,"d":2}"#));
}

// ---------------------------------------------------------------------------
// Determinism
// ---------------------------------------------------------------------------

#[test]
fn canonical_output_is_deterministic_regardless_of_insertion_order() {
    let forward = run(
        "{}",
        r#"[{"op":"add","path":"/z","value":1},{"op":"add","path":"/a","value":{"y":2,"b":3}},{"op":"add","path":"/m","value":[]}]"#,
    )
    .unwrap();
    let reverse = run(
        "{}",
        r#"[{"op":"add","path":"/m","value":[]},{"op":"add","path":"/a","value":{"b":3,"y":2}},{"op":"add","path":"/z","value":1}]"#,
    )
    .unwrap();
    let c = canon(&forward);
    assert_eq!(c, canon(&reverse));
    assert_eq!(c, r#"{"a":{"b":3,"y":2},"m":[],"z":1}"#);
    for _ in 0..3 {
        assert_eq!(canon(&forward.clone()), c);
    }
}

#[test]
fn error_display_is_informative() {
    let err = PatchError::IndexOutOfBounds {
        path: "/x/9".to_owned(),
        index: 9,
        len: 2,
    };
    assert!(err.to_string().contains("9") && err.to_string().contains("2"));
    let err: PatchError = PointerError::MissingLeadingSlash.into();
    assert!(std::error::Error::source(&err).is_some());
}
