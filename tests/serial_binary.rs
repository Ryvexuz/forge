use foundation::serial::{decode_binary, encode_binary, SerialError, Value, MAX_DEPTH};
use std::collections::BTreeMap;

#[test]
fn binary_round_trip_is_byte_identical() {
    let mut map = BTreeMap::new();
    map.insert("id".to_string(), Value::Int(123456789));
    map.insert("mesh".to_string(), Value::Bytes(vec![1, 2, 3, 4, 255]));
    map.insert("name".to_string(), Value::Str("car_chassis".to_string()));
    map.insert("ok".to_string(), Value::Bool(false));
    map.insert("scale".to_string(), Value::Float(1.25));
    map.insert("tags".to_string(), Value::List(vec![Value::Null, Value::Str("rigid".into())]));

    let root = Value::Map(map);
    let bytes = encode_binary(&root).unwrap();
    assert!(bytes.starts_with(b"BSBN"));
    let decoded = decode_binary(&bytes).unwrap();
    assert_eq!(decoded, root);
    assert_eq!(encode_binary(&decoded).unwrap(), bytes);
}

#[test]
fn binary_refuses_malformed_and_deep_inputs() {
    let valid = encode_binary(&Value::Bool(true)).unwrap();
    let mut with_trailing = valid.clone();
    with_trailing.push(0);
    assert_eq!(decode_binary(&with_trailing), Err(SerialError::TrailingBytes));

    let mut bad_bool = valid;
    bad_bool[7] = 2;
    assert_eq!(decode_binary(&bad_bool), Err(SerialError::InvalidBoolByte(2)));

    let mut neg_zero = vec![b'B', b'S', b'B', b'N', 1, 0, 3];
    neg_zero.extend_from_slice(&(-0.0_f64).to_bits().to_le_bytes());
    assert_eq!(decode_binary(&neg_zero), Err(SerialError::NegativeZeroFloat));

    let mut v = Value::Null;
    for _ in 0..=MAX_DEPTH {
        v = Value::List(vec![v]);
    }
    assert_eq!(encode_binary(&v), Err(SerialError::DepthLimitExceeded { max: MAX_DEPTH }));
}
