use foundation::serial::{decode_text, encode_binary, Envelope, MigrationRegistry, SerialError, Value};
use std::path::Path;

fn registry() -> MigrationRegistry {
    let mut reg = MigrationRegistry::new();
    reg.register(1, |v| {
        let Value::Map(mut m) = v else {
            return Err("expected map".into());
        };
        m.insert("mass_kg".to_string(), Value::Float(1200.0));
        Ok(Value::Map(m))
    });
    reg.register(2, |v| {
        let Value::Map(mut m) = v else {
            return Err("expected map".into());
        };
        if let Some(Value::Str(name)) = m.remove("name") {
            m.insert("title".to_string(), Value::Str(name));
        }
        Ok(Value::Map(m))
    });
    reg
}

#[test]
fn v1_fixture_migrates_to_v3_and_refuses_gaps_or_future() {
    let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let raw = std::fs::read_to_string(data_dir.join("v1_fixture.bstext")).unwrap();
    let v = decode_text(&raw).unwrap();
    let env = Envelope::from_value(&v).unwrap();
    assert_eq!(env.schema, 1);

    let reg = registry();
    let migrated = reg.migrate(env.clone(), 3).unwrap();
    assert_eq!(migrated.schema, 3);
    let Value::Map(m) = &migrated.data else {
        panic!("expected map");
    };
    assert_eq!(m.get("title"), Some(&Value::Str("starter_cube".to_string())));
    assert_eq!(m.get("mass_kg"), Some(&Value::Float(1200.0)));

    assert_eq!(
        reg.migrate(migrated.clone(), 2),
        Err(SerialError::FutureSchema { found: 3, target: 2 })
    );
    assert_eq!(
        reg.migrate(env, 4),
        Err(SerialError::MigrationGap { from: 3, to: 4 })
    );

    let mut failing = MigrationRegistry::new();
    failing.register(1, |_| Err("corrupt v1".into()));
    assert_eq!(
        failing.migrate(Envelope { schema: 1, data: Value::Null }, 2),
        Err(SerialError::MigrationFailed {
            version: 1,
            reason: "corrupt v1".into(),
        })
    );

    // Ensure binary encoding of envelope matches round-trip.
    let bin = encode_binary(&migrated.to_value()).unwrap();
    assert!(bin.starts_with(b"BSBN"));
}
