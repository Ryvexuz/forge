//! What parts of a graph are called for people.

use animation_core::graph_def::{CompareOp, ConditionDef, EaseDef, ParameterKind};

pub const NUMBER_TESTS: [(CompareOp, &str); 6] = [
    (CompareOp::Greater, "is above"),
    (CompareOp::GreaterEqual, "is at least"),
    (CompareOp::Less, "is below"),
    (CompareOp::LessEqual, "is at most"),
    (CompareOp::Equal, "is exactly"),
    (CompareOp::NotEqual, "is not"),
];
pub const SWITCH_TESTS: [(CompareOp, &str); 2] =
    [(CompareOp::IsTrue, "is on"), (CompareOp::IsFalse, "is off")];
pub const TRIGGER_TESTS: [(CompareOp, &str); 1] = [(CompareOp::Triggered, "is set off")];

/// What can be asked about a parameter.
pub fn tests(kind: ParameterKind) -> &'static [(CompareOp, &'static str)] {
    match kind {
        ParameterKind::Float { .. } => &NUMBER_TESTS,
        ParameterKind::Bool { .. } => &SWITCH_TESTS,
        ParameterKind::Trigger => &TRIGGER_TESTS,
    }
}

pub const EASES: [(EaseDef, &str); 10] = [
    (EaseDef::Linear, "Even"),
    (EaseDef::SineInOut, "Soft start and end"),
    (EaseDef::SineIn, "Soft start"),
    (EaseDef::SineOut, "Soft end"),
    (EaseDef::QuadInOut, "Softer start and end"),
    (EaseDef::QuadIn, "Softer start"),
    (EaseDef::QuadOut, "Softer end"),
    (EaseDef::CubicInOut, "Softest start and end"),
    (EaseDef::CubicIn, "Softest start"),
    (EaseDef::CubicOut, "Softest end"),
];

fn plain(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// `speed > 0.5`.
pub fn condition(test: &ConditionDef) -> String {
    let (name, value) = (&test.param, plain(test.value));
    match test.op {
        CompareOp::Greater => format!("{name} > {value}"),
        CompareOp::GreaterEqual => format!("{name} ≥ {value}"),
        CompareOp::Less => format!("{name} < {value}"),
        CompareOp::LessEqual => format!("{name} ≤ {value}"),
        CompareOp::Equal => format!("{name} = {value}"),
        CompareOp::NotEqual => format!("{name} ≠ {value}"),
        CompareOp::IsTrue | CompareOp::Triggered => name.clone(),
        CompareOp::IsFalse => format!("not {name}"),
    }
}
