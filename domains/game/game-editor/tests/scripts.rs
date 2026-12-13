use game_editor::{ScriptGraph, ScriptOp::*};
use std::collections::BTreeMap;

fn error(ops: Vec<game_editor::ScriptOp>, root: usize, expected: &str) {
    let vars = BTreeMap::from([("bad".into(), f64::INFINITY)]);
    let err = ScriptGraph { ops }.eval(root, &vars).unwrap_err();
    assert!(err.contains(expected), "{err}");
}

#[test]
fn invalid_arithmetic_is_not_a_gameplay_signal() {
    error(vec![Const(f64::NAN)], 0, "non-finite");
    error(vec![Param("bad".into())], 0, "non-finite");
    error(vec![Const(f64::MAX), Add(0, 0)], 1, "non-finite");
    error(vec![Const(1.), Mul(0, 10)], 1, "10");
    error(vec![Param("unknown".into())], 0, "unknown");
}

#[test]
fn invalid_clamp_is_an_error() {
    for min in [2., f64::NAN, f64::NEG_INFINITY] {
        error(
            vec![
                Const(0.),
                Clamp {
                    src: 0,
                    min,
                    max: 1.,
                },
            ],
            1,
            "clamp",
        );
    }
}

#[test]
fn invalid_script_size_rejected_before_dispatch() {
    error(vec![Const(1.); 1025], 0, "1024");
}

#[test]
fn cycles_and_shared_inputs_do_not_recurse() {
    error(vec![Mul(0, 0)], 0, "cycle");
    error(vec![Mul(1, 2), Const(1.), Add(0, 1)], 0, "cycle");
    let mut ops = vec![Const(1.)];
    for i in 0..1022 {
        ops.push(Mul(i, i));
    }
    ops.push(Add(0, 1022));
    assert_eq!(
        ScriptGraph { ops }.eval(1023, &BTreeMap::new()).unwrap(),
        2.
    );
    let forward = ScriptGraph {
        ops: vec![Add(2, 1), Const(1.), Const(2.)],
    };
    assert_eq!(forward.eval(0, &BTreeMap::new()).unwrap(), 3.);
}
