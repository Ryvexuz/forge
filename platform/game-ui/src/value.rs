//! Loose values as scripts write them, before they become properties.

/// A number, word, switch or list.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Flag(bool),
    Number(f32),
    Text(String),
    List(Vec<Value>),
}

impl Value {
    pub(crate) fn number(&self) -> Result<f32, String> {
        match self {
            Self::Number(v) if v.is_finite() => Ok(*v),
            other => Err(format!("needs a number, not {}", other.kind())),
        }
    }

    pub(crate) fn at_least_zero(&self) -> Result<f32, String> {
        match self.number()? {
            v if v >= 0.0 => Ok(v),
            _ => Err("cannot be negative".to_owned()),
        }
    }

    pub(crate) fn text(&self) -> Result<&str, String> {
        match self {
            Self::Text(text) => Ok(text),
            other => Err(format!("needs a text, not {}", other.kind())),
        }
    }

    pub(crate) fn flag(&self) -> Result<bool, String> {
        match self {
            Self::Flag(v) => Ok(*v),
            other => Err(format!("needs true or false, not {}", other.kind())),
        }
    }

    pub(crate) fn numbers(&self) -> Result<Vec<f32>, String> {
        match self {
            Self::List(list) => list.iter().map(Self::number).collect(),
            other => Ok(vec![other.number()?]),
        }
    }

    pub(crate) fn pair(&self) -> Result<[f32; 2], String> {
        match *self.numbers()? {
            [both] => Ok([both; 2]),
            [x, y] => Ok([x, y]),
            _ => Err("needs one or two numbers".to_owned()),
        }
    }

    /// Left, top, right, bottom. One number is for all sides, two are for the sides and for top
    /// and bottom.
    pub(crate) fn sides(&self) -> Result<[f32; 4], String> {
        match *self.numbers()? {
            [all] => Ok([all; 4]),
            [x, y] => Ok([x, y, x, y]),
            [left, top, right, bottom] => Ok([left, top, right, bottom]),
            _ => Err("needs one, two or four numbers".to_owned()),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Flag(_) => "a switch",
            Self::Number(_) => "a number",
            Self::Text(_) => "a text",
            Self::List(_) => "a list",
        }
    }
}

/// Red, green, blue and opacity as they are written in colour codes, 0 to 1.
pub type Color = [f32; 4];

/// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`, or three or four numbers from 0 to 1.
pub(crate) fn color(value: &Value) -> Result<Color, String> {
    let wrong = "needs a colour like \"#ffcc00\" or {1, 0.8, 0}";
    match value {
        Value::Text(text) => {
            let digits = text.strip_prefix('#').ok_or(wrong)?;
            let nibbles: Option<Vec<u32>> = digits.chars().map(|c| c.to_digit(16)).collect();
            let nibbles = nibbles.ok_or(wrong)?;
            let bytes: Vec<u32> = match nibbles.len() {
                3 | 4 => nibbles.iter().map(|n| n * 17).collect(),
                6 | 8 => nibbles.chunks(2).map(|n| n[0] * 16 + n[1]).collect(),
                _ => return Err(wrong.to_owned()),
            };
            let mut out = [1.0; 4];
            for (slot, byte) in out.iter_mut().zip(bytes) {
                *slot = byte as f32 / 255.0;
            }
            Ok(out)
        }
        Value::List(_) => {
            let numbers = value.numbers().map_err(|_| wrong)?;
            let out = match *numbers {
                [r, g, b] => [r, g, b, 1.0],
                [r, g, b, a] => [r, g, b, a],
                _ => return Err(wrong.to_owned()),
            };
            Ok(out.map(|v| v.clamp(0.0, 1.0)))
        }
        _ => Err(wrong.to_owned()),
    }
}

/// The shortest code for a colour, rounded to 255 steps.
pub(crate) fn write_color(color: Color) -> Value {
    let bytes = color.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    let shown = if bytes[3] == 255 {
        &bytes[..3]
    } else {
        &bytes[..]
    };
    let short = shown.iter().all(|byte| byte % 17 == 0);
    let digits = shown.iter().map(|byte| match short {
        true => format!("{:x}", byte / 17),
        false => format!("{byte:02x}"),
    });
    Value::Text(format!("#{}", digits.collect::<String>()))
}
