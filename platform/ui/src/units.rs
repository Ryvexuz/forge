//! Units and the small sums people type into number fields.
//!
//! A field for lengths stores metres but accepts `12 mm`, `3 ft + 4 in` or
//! `(2.5m - 40cm) / 2`. A number without a unit is in the unit the field shows.

use std::fmt;

/// What a number field measures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Unit {
    /// Written after the number, such as `m`. Empty for a plain number.
    pub shown: &'static str,
    /// Stored value of one shown unit.
    pub scale: f64,
    /// Every unit that may be typed, with its stored value.
    pub accepts: &'static [(&'static str, f64)],
}

const RADIANS_PER_DEGREE: f64 = std::f64::consts::PI / 180.0;

impl Unit {
    pub const NONE: Self = Self {
        shown: "",
        scale: 1.0,
        accepts: &[],
    };
    /// Stored in metres.
    pub const LENGTH: Self = Self {
        shown: "m",
        scale: 1.0,
        accepts: &[
            ("µm", 1e-6),
            ("um", 1e-6),
            ("mm", 1e-3),
            ("cm", 1e-2),
            ("dm", 1e-1),
            ("m", 1.0),
            ("km", 1e3),
            ("in", 0.0254),
            ("\"", 0.0254),
            ("ft", 0.3048),
            ("'", 0.3048),
            ("yd", 0.9144),
            ("mi", 1609.344),
        ],
    };
    /// Stored in metres, shown in millimetres.
    pub const MILLIMETRES: Self = Self {
        shown: "mm",
        scale: 1e-3,
        ..Self::LENGTH
    };
    /// Stored in radians, shown in degrees.
    pub const ANGLE: Self = Self {
        shown: "°",
        scale: RADIANS_PER_DEGREE,
        accepts: &[
            ("°", RADIANS_PER_DEGREE),
            ("deg", RADIANS_PER_DEGREE),
            ("rad", 1.0),
            ("turn", std::f64::consts::TAU),
        ],
    };
    /// Stored and shown in degrees.
    pub const DEGREES: Self = Self {
        shown: "°",
        scale: 1.0,
        accepts: &[
            ("°", 1.0),
            ("deg", 1.0),
            ("rad", 1.0 / RADIANS_PER_DEGREE),
            ("turn", 360.0),
        ],
    };
    /// Stored in metres per second.
    pub const SPEED: Self = Self {
        shown: "m/s",
        scale: 1.0,
        accepts: &[("m/s", 1.0), ("km/h", 1.0 / 3.6), ("mph", 0.447_04)],
    };
    /// Stored in metres per second squared.
    pub const ACCELERATION: Self = Self {
        shown: "m/s²",
        scale: 1.0,
        accepts: &[("m/s²", 1.0), ("m/s2", 1.0)],
    };
    /// Stored in seconds.
    pub const TIME: Self = Self {
        shown: "s",
        scale: 1.0,
        accepts: &[
            ("us", 1e-6),
            ("µs", 1e-6),
            ("ms", 1e-3),
            ("s", 1.0),
            ("min", 60.0),
            ("h", 3600.0),
        ],
    };
    /// Stored in kilograms.
    pub const MASS: Self = Self {
        shown: "kg",
        scale: 1.0,
        accepts: &[
            ("mg", 1e-6),
            ("g", 1e-3),
            ("kg", 1.0),
            ("t", 1e3),
            ("lb", 0.453_592_37),
        ],
    };
    /// How loud something is beside what it was.
    pub const DECIBELS: Self = Self {
        shown: "dB",
        scale: 1.0,
        accepts: &[("dB", 1.0)],
    };
    /// Beats in a minute.
    pub const TEMPO: Self = Self {
        shown: "bpm",
        scale: 1.0,
        accepts: &[("bpm", 1.0)],
    };
    pub const HERTZ: Self = Self {
        shown: "Hz",
        scale: 1.0,
        accepts: &[("Hz", 1.0), ("kHz", 1e3)],
    };
    /// Twelve of them double the pitch.
    pub const SEMITONES: Self = Self {
        shown: "st",
        scale: 1.0,
        accepts: &[("st", 1.0), ("ct", 0.01), ("oct", 12.0)],
    };
    /// Stored from 0 to 1.
    pub const PERCENT: Self = Self {
        shown: "%",
        scale: 0.01,
        accepts: &[("%", 0.01)],
    };
}

/// Why a typed value was refused. The text is shown next to the field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpressionError {
    Empty,
    Unexpected(String),
    UnknownUnit {
        typed: String,
        known: Vec<&'static str>,
    },
    UnitTwice,
    MissingBracket,
    NotFinite,
}

impl fmt::Display for ExpressionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "Type a number."),
            Self::Unexpected(what) if what.is_empty() => {
                write!(f, "Something is missing at the end.")
            }
            Self::Unexpected(what) => write!(f, "“{what}” does not belong here."),
            Self::UnknownUnit { typed, known } if known.is_empty() => {
                write!(f, "This number has no unit, so “{typed}” does not fit.")
            }
            Self::UnknownUnit { typed, known } => {
                write!(f, "“{typed}” is not a unit here. Try {}.", known.join(", "))
            }
            Self::UnitTwice => write!(f, "Two values with units cannot be multiplied."),
            Self::MissingBracket => write!(f, "A closing bracket is missing."),
            Self::NotFinite => write!(f, "This has no finite result."),
        }
    }
}

/// A typed change: a value, or something to do to each current value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Entry {
    Set(f64),
    /// `+= 5`
    Add(f64),
    /// `*= 2`, and `/= 2` as a half.
    Multiply(f64),
}

impl Entry {
    pub fn apply(self, value: f64) -> f64 {
        match self {
            Self::Set(new) => new,
            Self::Add(amount) => value + amount,
            Self::Multiply(factor) => value * factor,
        }
    }
}

/// Reads what someone typed into a field with this unit, as stored values.
pub fn parse(text: &str, unit: &Unit) -> Result<Entry, ExpressionError> {
    let text = text.trim();
    for (operator, kind) in [("+=", 0), ("-=", 1), ("*=", 2), ("/=", 3)] {
        if let Some(rest) = text.strip_prefix(operator) {
            return match kind {
                0 => evaluate(rest, unit).map(Entry::Add),
                1 => evaluate(rest, unit).map(|v| Entry::Add(-v)),
                _ => {
                    let factor = evaluate(rest, &Unit::NONE)?;
                    let factor = if kind == 2 { factor } else { 1.0 / factor };
                    if factor.is_finite() {
                        Ok(Entry::Multiply(factor))
                    } else {
                        Err(ExpressionError::NotFinite)
                    }
                }
            };
        }
    }
    evaluate(text, unit).map(Entry::Set)
}

fn evaluate(text: &str, unit: &Unit) -> Result<f64, ExpressionError> {
    let mut parser = Parser {
        rest: text.trim(),
        unit,
        depth: 0,
    };
    if parser.rest.is_empty() {
        return Err(ExpressionError::Empty);
    }
    let result = parser.sum()?;
    if !parser.rest.is_empty() {
        return Err(parser.unexpected());
    }
    let value = result.stored(unit);
    if value.is_finite() {
        Ok(value)
    } else {
        Err(ExpressionError::NotFinite)
    }
}

/// A number that may already carry a unit.
#[derive(Clone, Copy)]
struct Quantity {
    value: f64,
    has_unit: bool,
}

impl Quantity {
    fn stored(self, unit: &Unit) -> f64 {
        if self.has_unit {
            self.value
        } else {
            self.value * unit.scale
        }
    }
}

struct Parser<'a> {
    rest: &'a str,
    unit: &'a Unit,
    depth: u32,
}

impl Parser<'_> {
    fn unexpected(&self) -> ExpressionError {
        let word: String = self
            .rest
            .chars()
            .take_while(|c| !c.is_whitespace())
            .take(12)
            .collect();
        ExpressionError::Unexpected(word)
    }

    fn take(&mut self, symbols: &[char]) -> Option<char> {
        let next = self.rest.chars().next()?;
        symbols.contains(&next).then(|| {
            self.rest = self.rest[next.len_utf8()..].trim_start();
            next
        })
    }

    fn sum(&mut self) -> Result<Quantity, ExpressionError> {
        let mut total = self.product()?;
        while let Some(operator) = self.take(&['+', '-', '−']) {
            let mut next = self.product()?;
            if total.has_unit != next.has_unit {
                // `5 + 20cm` in a field that shows metres means 5 metres.
                total = Quantity {
                    value: total.stored(self.unit),
                    has_unit: true,
                };
                next = Quantity {
                    value: next.stored(self.unit),
                    has_unit: true,
                };
            }
            total.value += if operator == '+' {
                next.value
            } else {
                -next.value
            };
        }
        Ok(total)
    }

    fn product(&mut self) -> Result<Quantity, ExpressionError> {
        let mut total = self.signed()?;
        while let Some(operator) = self.take(&['*', '×', '/', '÷']) {
            let next = self.signed()?;
            if matches!(operator, '*' | '×') {
                if total.has_unit && next.has_unit {
                    return Err(ExpressionError::UnitTwice);
                }
                total.value *= next.value;
                total.has_unit |= next.has_unit;
            } else {
                if next.has_unit && !total.has_unit {
                    return Err(ExpressionError::UnitTwice);
                }
                total.value /= next.value;
                total.has_unit &= !next.has_unit;
            }
        }
        Ok(total)
    }

    fn signed(&mut self) -> Result<Quantity, ExpressionError> {
        self.depth += 1;
        if self.depth > 64 {
            return Err(self.unexpected());
        }
        let result = match self.take(&['-', '−', '+']) {
            Some('+') => self.signed(),
            Some(_) => self.signed().map(|q| Quantity {
                value: -q.value,
                ..q
            }),
            None => self.power(),
        };
        self.depth -= 1;
        result
    }

    fn power(&mut self) -> Result<Quantity, ExpressionError> {
        let base = self.atom()?;
        if self.take(&['^']).is_none() {
            return Ok(base);
        }
        let exponent = self.signed()?;
        if base.has_unit || exponent.has_unit {
            return Err(ExpressionError::UnitTwice);
        }
        Ok(Quantity {
            value: base.value.powf(exponent.value),
            has_unit: false,
        })
    }

    fn atom(&mut self) -> Result<Quantity, ExpressionError> {
        let mut quantity = if self.take(&['(']).is_some() {
            let inner = self.sum()?;
            if self.take(&[')']).is_none() {
                return Err(if self.rest.is_empty() {
                    ExpressionError::MissingBracket
                } else {
                    self.unexpected()
                });
            }
            inner
        } else if let Some(rest) = self.rest.strip_prefix("pi").or(self.rest.strip_prefix('π')) {
            self.rest = rest.trim_start();
            Quantity {
                value: std::f64::consts::PI,
                has_unit: false,
            }
        } else {
            Quantity {
                value: self.number()?,
                has_unit: false,
            }
        };
        if let Some(scale) = self.unit_name()? {
            if quantity.has_unit {
                return Err(ExpressionError::UnitTwice);
            }
            quantity = Quantity {
                value: quantity.value * scale,
                has_unit: true,
            };
        }
        Ok(quantity)
    }

    fn number(&mut self) -> Result<f64, ExpressionError> {
        let bytes = self.rest.as_bytes();
        let mut end = 0;
        while end < bytes.len()
            && (bytes[end].is_ascii_digit() || matches!(bytes[end], b'.' | b','))
        {
            end += 1;
        }
        // An exponent, but not the start of a unit.
        if end > 0 && end < bytes.len() && matches!(bytes[end], b'e' | b'E') {
            let mut digits = end + 1;
            if digits < bytes.len() && matches!(bytes[digits], b'+' | b'-') {
                digits += 1;
            }
            if digits < bytes.len() && bytes[digits].is_ascii_digit() {
                end = digits;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
            }
        }
        // Many people type a comma for the decimal point.
        let text = self.rest[..end].replace(',', ".");
        let value = text.parse().map_err(|_| self.unexpected())?;
        self.rest = self.rest[end..].trim_start();
        Ok(value)
    }

    fn unit_name(&mut self) -> Result<Option<f64>, ExpressionError> {
        // Such as `km/h`, which would be a division otherwise.
        let whole = self.unit.accepts.iter().find_map(|&(name, scale)| {
            let rest = self.rest.strip_prefix(name)?;
            (name.contains('/') && !rest.starts_with(|c: char| c.is_alphanumeric() || c == '²'))
                .then_some((rest, scale))
        });
        if let Some((rest, scale)) = whole {
            self.rest = rest.trim_start();
            return Ok(Some(scale));
        }
        let end = self
            .rest
            .find(|c: char| !(c.is_alphabetic() || matches!(c, '%' | '°' | '"' | '\'')))
            .unwrap_or(self.rest.len());
        if end == 0 {
            return Ok(None);
        }
        let name = &self.rest[..end];
        let found = self
            .unit
            .accepts
            .iter()
            .find(|(known, _)| *known == name)
            .or_else(|| {
                self.unit
                    .accepts
                    .iter()
                    .find(|(known, _)| known.eq_ignore_ascii_case(name))
            });
        match found {
            Some(&(_, scale)) => {
                self.rest = self.rest[end..].trim_start();
                Ok(Some(scale))
            }
            None => Err(ExpressionError::UnknownUnit {
                typed: name.to_owned(),
                known: self
                    .unit
                    .accepts
                    .iter()
                    .map(|&(name, _)| name)
                    .filter(|name| name.is_ascii() && !matches!(*name, "\"" | "'" | "um" | "us"))
                    .collect(),
            }),
        }
    }
}

/// Writes a stored value the way the field shows it, without the unit. Trailing
/// zeros beyond `min_decimals` are left out.
pub fn format(value: f64, unit: &Unit, min_decimals: usize, max_decimals: usize) -> String {
    if !value.is_finite() {
        return "–".to_owned();
    }
    let shown = value / unit.scale;
    if shown != 0.0 && !(1e-6..1e12).contains(&shown.abs()) {
        return format!("{shown:.3e}");
    }
    let mut text = format!("{shown:.max_decimals$}");
    if text.contains('.') {
        let keep = text.len() - max_decimals + min_decimals;
        while text.len() > keep && text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    if text
        .trim_start_matches('-')
        .bytes()
        .all(|b| matches!(b, b'0' | b'.'))
    {
        text = text.trim_start_matches('-').to_owned();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn length(text: &str) -> f64 {
        match parse(text, &Unit::LENGTH) {
            Ok(Entry::Set(value)) => value,
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn sums_follow_the_usual_order() {
        assert_eq!(length("1 + 2 * 3"), 7.0);
        assert_eq!(length("(1 + 2) * 3"), 9.0);
        assert_eq!(length("-2 ^ 2"), -4.0);
        assert_eq!(length("2 ^ 3 ^ 2"), 512.0);
        assert_eq!(length("10 / 4 / 5"), 0.5);
        assert_eq!(length("1e3 - 1"), 999.0);
        assert_eq!(length("1,5"), 1.5);
        assert!((length("2 * pi") - std::f64::consts::TAU).abs() < 1e-12);
    }

    #[test]
    fn units_are_converted() {
        assert!((length("12mm") - 0.012).abs() < 1e-15);
        assert!((length("5 + 20cm") - 5.2).abs() < 1e-12);
        assert!((length("3 ft + 4 in") - 1.016).abs() < 1e-12);
        assert!((length("(2.5m - 40 cm) / 2") - 1.05).abs() < 1e-12);
        assert!((length("6m / 2m") - 3.0).abs() < 1e-12);
        let Ok(Entry::Set(angle)) = parse("90", &Unit::ANGLE) else {
            panic!()
        };
        assert!((angle - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
        let Ok(Entry::Set(shown)) = parse("5", &Unit::MILLIMETRES) else {
            panic!()
        };
        assert!((shown - 0.005).abs() < 1e-15);
    }

    #[test]
    fn units_may_be_shares_of_others() {
        let speed = |text| parse(text, &Unit::SPEED);
        assert_eq!(speed("3 m/s"), Ok(Entry::Set(3.0)));
        assert_eq!(speed("36km/h + 1"), Ok(Entry::Set(11.0)));
        assert_eq!(speed("(4 m/s) / 2"), Ok(Entry::Set(2.0)));
        assert!(speed("3 m/st").is_err());
        let pull = |text| parse(text, &Unit::ACCELERATION);
        assert_eq!(pull("9.81 m/s²"), Ok(Entry::Set(9.81)));
        assert_eq!(pull("9.81 m/s2"), Ok(Entry::Set(9.81)));
        assert_eq!(parse("0.5 turn", &Unit::DEGREES), Ok(Entry::Set(180.0)));
    }

    #[test]
    fn relative_entries_change_each_value() {
        assert_eq!(parse("+=5", &Unit::NONE), Ok(Entry::Add(5.0)));
        assert_eq!(parse("-= 2", &Unit::NONE), Ok(Entry::Add(-2.0)));
        assert_eq!(parse("*=3", &Unit::LENGTH), Ok(Entry::Multiply(3.0)));
        assert_eq!(parse("/=4", &Unit::NONE), Ok(Entry::Multiply(0.25)));
        assert_eq!(Entry::Add(5.0).apply(1.0), 6.0);
    }

    #[test]
    fn mistakes_are_refused_with_a_reason() {
        for (text, unit, reason) in [
            ("", Unit::NONE, "Type a number."),
            ("2 +", Unit::NONE, "Something is missing at the end."),
            ("2 3", Unit::NONE, "“3” does not belong here."),
            ("(1 + 2", Unit::NONE, "A closing bracket is missing."),
            ("1 / 0", Unit::NONE, "This has no finite result."),
            (
                "2m * 3m",
                Unit::LENGTH,
                "Two values with units cannot be multiplied.",
            ),
            (
                "3 kg",
                Unit::NONE,
                "This number has no unit, so “kg” does not fit.",
            ),
            ("3 kg", Unit::PERCENT, "“kg” is not a unit here. Try %."),
        ] {
            let error = parse(text, &unit).expect_err(text);
            assert_eq!(error.to_string(), reason, "{text}");
        }
    }

    #[test]
    fn numbers_are_written_without_noise() {
        assert_eq!(format(1.5, &Unit::NONE, 0, 3), "1.5");
        assert_eq!(format(2.0, &Unit::NONE, 0, 3), "2");
        assert_eq!(format(2.0, &Unit::NONE, 2, 3), "2.00");
        assert_eq!(format(-0.0001, &Unit::NONE, 0, 3), "0");
        assert_eq!(format(0.25, &Unit::PERCENT, 0, 1), "25");
        assert_eq!(format(std::f64::consts::PI, &Unit::ANGLE, 0, 2), "180");
        assert_eq!(format(100.0, &Unit::NONE, 0, 0), "100");
    }
}
