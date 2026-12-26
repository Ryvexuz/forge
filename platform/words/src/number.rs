//! Numbers, percentages and prices in the way of a language.

use crate::customs::{self, Customs};
use crate::language::Language;

/// Digits after the point that somebody may ask for.
const MAX_DIGITS: u8 = 12;

/// How a number is to be written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Style {
    /// Fewest and most digits after the point. None is what is usual: up to three, or those of the
    /// currency.
    pub digits: Option<(u8, u8)>,
    pub kind: Kind,
    /// Whether numbers above zero get a sign too.
    pub plus: bool,
    /// Whether there are marks between thousands.
    pub groups: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Plain,
    /// 0.2 is 20 %.
    Percent,
    /// The code of a currency, such as EUR.
    Money(String),
}

impl Default for Style {
    fn default() -> Self {
        Self {
            digits: None,
            kind: Kind::Plain,
            plus: false,
            groups: true,
        }
    }
}

impl Style {
    /// Reads what follows `number` in a message: `integer`, `percent`, or a skeleton as in the ICU
    /// such as `::currency/EUR .00`.
    pub fn read(text: &str) -> Result<Self, String> {
        let mut out = Self::default();
        match text {
            "" => return Ok(out),
            "integer" => {
                out.digits = Some((0, 0));
                return Ok(out);
            }
            "percent" => {
                out.kind = Kind::Percent;
                return Ok(out);
            }
            _ => {}
        }
        let known = "`integer`, `percent` or a skeleton such as `::.00`";
        let words = text.strip_prefix("::");
        let words =
            words.ok_or_else(|| format!("`{text}` is no style for a number: use {known}"))?;
        for word in words.split_whitespace() {
            match word {
                "percent" => out.kind = Kind::Percent,
                "sign-always" | "+!" => out.plus = true,
                "group-off" | ",_" => out.groups = false,
                "precision-integer" | "." => out.digits = Some((0, 0)),
                _ => {
                    if let Some(code) = word.strip_prefix("currency/") {
                        if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
                            return Err(format!("`{code}` is no currency: use a code such as EUR"));
                        }
                        out.kind = Kind::Money(code.to_owned());
                        continue;
                    }
                    let digits = word.strip_prefix('.').and_then(|digits| {
                        let fewest = digits.bytes().take_while(|b| *b == b'0').count();
                        let more = digits[fewest..].bytes().all(|b| b == b'#');
                        let counts = (fewest as u8, digits.len() as u8);
                        (more && digits.len() <= usize::from(MAX_DIGITS)).then_some(counts)
                    });
                    out.digits = Some(digits.ok_or_else(|| {
                        format!(
                            "`{word}` is not known for numbers: use .00, .0#, percent, currency/EUR, sign-always or group-off"
                        )
                    })?);
                }
            }
        }
        Ok(out)
    }

    /// The digits of a number without a sign, with a point, as the rules for plurals want them.
    pub fn digits(&self, value: f64) -> String {
        let value = match self.kind {
            // 0.07 * 100 is a little more than 7, which the rounding below takes care of.
            Kind::Percent => value * 100.0,
            _ => value,
        };
        let (fewest, most) = self.digits.unwrap_or(match &self.kind {
            Kind::Plain => (0, 3),
            Kind::Percent => (0, 0),
            Kind::Money(code) if matches!(&**code, "JPY" | "KRW" | "VND" | "CLP" | "ISK") => (0, 0),
            Kind::Money(_) => (2, 2),
        });
        let mut out = format!("{:.*}", usize::from(most), value.abs());
        if most > fewest {
            let point = out.len() - usize::from(most);
            let kept = out[point..].trim_end_matches('0').len().max(fewest.into());
            out.truncate(if kept == 0 { point - 1 } else { point + kept });
        }
        out
    }

    /// Writes a number in the way of a language.
    pub fn write(&self, value: f64, language: &Language) -> String {
        let of = customs::of(language.as_str());
        if value.is_nan() {
            return "–".to_owned();
        }
        let digits = self.digits(value);
        let zero = digits.bytes().all(|b| matches!(b, b'0' | b'.'));
        let sign = match value {
            _ if zero => "",
            v if v < 0.0 => of.minus,
            _ if self.plus => of.plus,
            _ => "",
        };
        let pattern = of.patterns[match self.kind {
            Kind::Plain => 0,
            Kind::Percent => 1,
            Kind::Money(_) => 2,
        }];
        let is_digit = |c: char| matches!(c, '#' | '0' | ',' | '.');
        let start = pattern.find(is_digit).unwrap_or(0);
        let end = pattern.rfind(is_digit).map_or(pattern.len(), |at| at + 1);
        let number = match value.is_finite() {
            true => self.group(&digits, &pattern[start..end], of),
            false => "∞".to_owned(),
        };
        let unit = match &self.kind {
            Kind::Money(code) => {
                let known = of.money.iter().find(|(known, _)| known == code);
                known.map_or(code.as_str(), |(_, sign)| *sign)
            }
            _ => of.percent,
        };
        let around = |part: &str| part.replace(['¤', '%'], unit);
        let (mut before, mut after) = (around(&pattern[..start]), around(&pattern[end..]));
        // A code does not stick to the number as a sign does.
        if before.ends_with(char::is_alphabetic) {
            before.push('\u{a0}');
        }
        if after.starts_with(char::is_alphabetic) {
            after.insert(0, '\u{a0}');
        }
        format!("{sign}{before}{number}{after}")
    }

    /// Puts marks between the groups of digits that a pattern such as `#,##,##0.###` shows.
    fn group(&self, digits: &str, pattern: &str, of: &Customs) -> String {
        let (whole, after) = digits.split_once('.').unwrap_or((digits, ""));
        let mut sizes = pattern.split('.').next().unwrap_or_default().rsplit(',');
        let first = sizes.next().map_or(0, str::len);
        // The outermost piece of the pattern only says that there are groups.
        let second = sizes
            .next()
            .filter(|_| sizes.next().is_some())
            .map_or(first, str::len);
        let grouped = self.groups && pattern.contains(',') && first > 0;
        let mut out = String::new();
        if grouped && whole.len() >= first + of.before_group {
            let (left, right) = whole.split_at(whole.len() - first);
            for (at, digit) in left.chars().enumerate() {
                if at > 0 && (left.len() - at).is_multiple_of(second) {
                    out += of.group;
                }
                out.push(digit);
            }
            out += of.group;
            out += right;
        } else {
            out += whole;
        }
        if !after.is_empty() {
            out += of.decimal;
            out += after;
        }
        of.digits(&out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(style: &str, value: f64, language: &str) -> String {
        let language = Language::new(language).unwrap();
        let written = Style::read(style).unwrap().write(value, &language);
        // Spaces that hold together look like others here.
        written.replace(['\u{a0}', '\u{202f}'], " ")
    }

    #[test]
    fn numbers_look_as_they_do_there() {
        for (language, is) in [
            ("en", "1,234,567.891"),
            ("de", "1.234.567,891"),
            ("de-AT", "1 234 567,891"),
            ("de-CH", "1'234'567.891"),
            ("fr", "1 234 567,891"),
            ("hi", "12,34,567.891"),
            ("fa", "۱٬۲۳۴٬۵۶۷٫۸۹۱"),
            ("ja", "1,234,567.891"),
            // Nobody has heard of it.
            ("tlh", "1,234,567.891"),
        ] {
            assert_eq!(write("", 1_234_567.891, language), is, "{language}");
        }
        // Some begin with the groups only at five digits.
        assert_eq!(write("", 1234.0, "pl"), "1234");
        assert_eq!(write("", 12345.0, "pl"), "12 345");
        assert_eq!(write("", 1234.0, "es"), "1234");
        assert_eq!(write("", 1234.0, "de"), "1.234");
    }

    #[test]
    fn styles() {
        assert_eq!(write("", 3.0, "en"), "3");
        assert_eq!(write("", 3.5, "en"), "3.5");
        assert_eq!(write("", 0.1 + 0.2, "en"), "0.3");
        assert_eq!(write("", -0.0001, "en"), "0");
        assert_eq!(write("", -1234.5, "sv"), "−1234,5".replace("1234", "1 234"));
        assert_eq!(write("integer", 2.6, "en"), "3");
        assert_eq!(write("::.00", 2.5, "de"), "2,50");
        assert_eq!(write("::.0#", 2.0, "de"), "2,0");
        assert_eq!(write("::.0#", 2.25, "de"), "2,25");
        assert_eq!(write("::+! .0", 2.0, "de"), "+2,0");
        assert_eq!(write("::sign-always", 0.0, "de"), "0");
        assert_eq!(write("::group-off", 12345.0, "en"), "12345");
        assert_eq!(write("percent", 0.07, "en"), "7%");
        assert_eq!(write("percent", 0.07, "de"), "7 %");
        assert_eq!(write("percent", 0.5, "tr"), "%50");
        assert_eq!(write("::percent .0", 0.1234, "fr"), "12,3 %");
        assert_eq!(write("::currency/EUR", 1234.5, "de"), "1.234,50 €");
        assert_eq!(write("::currency/USD", -5.0, "en"), "-$5.00");
        assert_eq!(write("::currency/JPY", 500.0, "ja"), "￥500");
        assert_eq!(write("::currency/CHF", 5.0, "en"), "CHF 5.00");
        assert_eq!(write("", f64::INFINITY, "en"), "∞");
        assert_eq!(write("", f64::NAN, "en"), "–");
        for wrong in [
            "float",
            "::x",
            "::.0a",
            "::currency/euro",
            "::.0000000000000",
        ] {
            assert!(Style::read(wrong).is_err(), "{wrong}");
        }
    }
}
