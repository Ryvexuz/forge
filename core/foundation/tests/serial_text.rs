use foundation::serial::{decode_text, encode_text, SerialError, Value, MAX_DEPTH};
use std::collections::BTreeMap;

#[test]
fn text_round_trip_is_byte_identical_and_strict() {
    let mut inner = BTreeMap::new();
    inner.insert("alpha".to_string(), Value::Int(-42));
    inner.insert("bytes".to_string(), Value::Bytes(vec![0xDE, 0xAD, 0xBE, 0xEF]));
    inner.insert("flag".to_string(), Value::Bool(true));
    inner.insert("label".to_string(), Value::Str("hello\n\"world\"".to_string()));
    inner.insert("none".to_string(), Value::Null);
    inner.insert("ratio".to_string(), Value::Float(3.5));

    let doc = Value::List(vec![Value::Map(inner), Value::Float(0.0)]);
    let encoded = encode_text(&doc).unwrap();
    let decoded = decode_text(&encoded).unwrap();
    assert_eq!(decoded, doc);
    assert_eq!(encode_text(&decoded).unwrap(), encoded);

    assert_eq!(encode_text(&Value::Float(f64::NAN)), Err(SerialError::NonFiniteFloat));
    assert!(matches!(decode_text("bad header\nnull"), Err(SerialError::InvalidHeader)));
    assert!(matches!(
        decode_text("bstext 1\n{\"b\": 1, \"a\": 2}\n"),
        Err(SerialError::NonCanonicalMapKeys)
    ));
}

#[test]
fn text_enforces_depth_limit_on_encode_and_decode() {
    let mut v = Value::Int(1);
    for _ in 0..=MAX_DEPTH {
        v = Value::List(vec![v]);
    }
    assert_eq!(encode_text(&v), Err(SerialError::DepthLimitExceeded { max: MAX_DEPTH }));

    let deep_text = format!("bstext 1\n{}1{}\n", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
    assert_eq!(
        decode_text(&deep_text),
        Err(SerialError::DepthLimitExceeded { max: MAX_DEPTH })
    );
}
