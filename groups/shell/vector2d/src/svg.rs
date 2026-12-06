//! SVG 1.1 subset parser producing [`Scene`] display lists.
//!
//! Any element or attribute outside the documented subset returns
//! [`SvgError::Unsupported`] rather than being silently ignored.

use std::collections::HashMap;
use std::fmt;

use crate::geom::{Matrix, Point};
use crate::paint::{Color, GradientStop, Paint, SpreadMode};
use crate::path::{FillRule, Path, PathCmd};
use crate::scene::{ClipDef, DrawCmd, GradientDef, PaintRef, Scene};
use crate::stroke::{LineCap, LineJoin, StrokeStyle};

/// Errors produced when parsing SVG documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvgError {
    Unsupported(String),
    Syntax(String),
    InvalidValue(String),
}

impl fmt::Display for SvgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(name) => write!(f, "unsupported SVG feature: {name}"),
            Self::Syntax(msg) => write!(f, "SVG syntax error: {msg}"),
            Self::InvalidValue(msg) => write!(f, "invalid SVG attribute value: {msg}"),
        }
    }
}

impl std::error::Error for SvgError {}

#[derive(Debug, Clone)]
enum XmlNode {
    Open {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    Close(String),
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn tokenize_xml(input: &str) -> Result<Vec<XmlNode>, SvgError> {
    let bytes = input.as_bytes();
    let mut i = 0_usize;
    let mut nodes = Vec::new();

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] != b'<' {
            // Skip text content between tags unless non-whitespace inside <style> (caught as Unsupported element).
            while i < bytes.len() && bytes[i] != b'<' {
                i += 1;
            }
            continue;
        }
        if input[i..].starts_with("<!--") {
            let end = input[i + 4..]
                .find("-->")
                .ok_or_else(|| SvgError::Syntax("unterminated XML comment".to_owned()))?;
            i += 4 + end + 3;
            continue;
        }
        if input[i..].starts_with("<?") {
            let end = input[i + 2..]
                .find("?>")
                .ok_or_else(|| SvgError::Syntax("unterminated processing instruction".to_owned()))?;
            i += 2 + end + 2;
            continue;
        }
        if input[i..].starts_with("<!") {
            let end = input[i + 2..]
                .find('>')
                .ok_or_else(|| SvgError::Syntax("unterminated XML declaration".to_owned()))?;
            i += 2 + end + 1;
            continue;
        }

        i += 1; // skip '<'
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(SvgError::Syntax("unexpected EOF after '<'".to_owned()));
        }

        if bytes[i] == b'/' {
            i += 1;
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            let name = input[start..i].to_owned();
            while i < bytes.len() && bytes[i] != b'>' {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(SvgError::Syntax("unterminated closing tag".to_owned()));
            }
            i += 1;
            nodes.push(XmlNode::Close(name));
            continue;
        }

        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = input[name_start..i].to_owned();
        if name.is_empty() {
            return Err(SvgError::Syntax("empty tag name".to_owned()));
        }

        let mut attrs = Vec::new();
        let mut self_closing = false;
        loop {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(SvgError::Syntax(format!("unterminated tag <{name}>")));
            }
            if bytes[i] == b'/' {
                self_closing = true;
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= bytes.len() || bytes[i] != b'>' {
                    return Err(SvgError::Syntax("expected '>' after '/'".to_owned()));
                }
                i += 1;
                break;
            }
            if bytes[i] == b'>' {
                i += 1;
                break;
            }

            let attr_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'='
                && bytes[i] != b'>'
                && bytes[i] != b'/'
            {
                i += 1;
            }
            let attr_name = input[attr_start..i].to_owned();
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b'=' {
                return Err(SvgError::Syntax(format!("expected '=' after attribute '{attr_name}'")));
            }
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
                return Err(SvgError::Syntax(format!("expected quoted value for '{attr_name}'")));
            }
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(SvgError::Syntax(format!("unterminated attribute '{attr_name}'")));
            }
            let val = unescape_xml(&input[val_start..i]);
            i += 1;
            attrs.push((attr_name, val));
        }

        nodes.push(XmlNode::Open {
            name,
            attrs,
            self_closing,
        });
    }

    Ok(nodes)
}

#[derive(Debug, Clone)]
enum PaintSpec {
    None,
    Solid(Color),
    Url(String),
}

#[derive(Debug, Clone)]
struct StyleState {
    transform: Matrix,
    fill: PaintSpec,
    stroke: PaintSpec,
    stroke_width: f32,
    stroke_cap: LineCap,
    stroke_join: LineJoin,
    miter_limit: f32,
    fill_rule: FillRule,
    opacity: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    clip: Option<String>,
}

impl Default for StyleState {
    fn default() -> Self {
        Self {
            transform: Matrix::IDENTITY,
            fill: PaintSpec::Solid(Color::BLACK),
            stroke: PaintSpec::None,
            stroke_width: 1.0,
            stroke_cap: LineCap::Butt,
            stroke_join: LineJoin::Miter,
            miter_limit: 4.0,
            fill_rule: FillRule::NonZero,
            opacity: 1.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            clip: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GradientUnits {
    ObjectBoundingBox,
    UserSpaceOnUse,
}

#[derive(Debug, Clone)]
enum GradKind {
    Linear {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    },
    Radial {
        cx: f32,
        cy: f32,
        r: f32,
        fx: Option<f32>,
        fy: Option<f32>,
    },
}

#[derive(Debug, Clone)]
struct GradProto {
    id: String,
    kind: GradKind,
    units: GradientUnits,
    spread: SpreadMode,
    transform: Matrix,
    stops: Vec<GradientStop>,
}

fn parse_len(s: &str, ref_dim: f32) -> Result<f32, SvgError> {
    let t = s.trim();
    if let Some(pct) = t.strip_suffix('%') {
        let v: f32 = pct
            .trim()
            .parse()
            .map_err(|_| SvgError::InvalidValue(format!("invalid percentage '{s}'")))?;
        return Ok((v / 100.0) * ref_dim);
    }
    let clean = t.strip_suffix("px").unwrap_or(t).trim();
    let v: f32 = clean
        .parse()
        .map_err(|_| SvgError::InvalidValue(format!("invalid number '{s}'")))?;
    if !v.is_finite() {
        return Err(SvgError::InvalidValue(format!("non-finite number '{s}'")));
    }
    Ok(v)
}

fn parse_grad_coord(s: &str) -> Result<f32, SvgError> {
    let t = s.trim();
    if let Some(pct) = t.strip_suffix('%') {
        let v: f32 = pct
            .trim()
            .parse()
            .map_err(|_| SvgError::InvalidValue(format!("invalid percentage '{s}'")))?;
        return Ok(v / 100.0);
    }
    let v: f32 = t
        .parse()
        .map_err(|_| SvgError::InvalidValue(format!("invalid number '{s}'")))?;
    if !v.is_finite() {
        return Err(SvgError::InvalidValue(format!("non-finite number '{s}'")));
    }
    Ok(v)
}

fn parse_num_list(s: &str) -> Result<Vec<f32>, SvgError> {
    let mut out = Vec::new();
    for part in s.split([',', ' ', '\t', '\r', '\n']) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let v: f32 = p
            .parse()
            .map_err(|_| SvgError::InvalidValue(format!("invalid number '{p}'")))?;
        if !v.is_finite() {
            return Err(SvgError::InvalidValue(format!("non-finite number '{p}'")));
        }
        out.push(v);
    }
    Ok(out)
}

fn parse_color(s: &str) -> Result<Color, SvgError> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix('#') {
        match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16)
                    .map_err(|_| SvgError::InvalidValue(format!("bad hex color '{s}'")))?;
                let g = u8::from_str_radix(&hex[1..2], 16)
                    .map_err(|_| SvgError::InvalidValue(format!("bad hex color '{s}'")))?;
                let b = u8::from_str_radix(&hex[2..3], 16)
                    .map_err(|_| SvgError::InvalidValue(format!("bad hex color '{s}'")))?;
                return Ok(Color::from_rgba8(r * 17, g * 17, b * 17, 255));
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16)
                    .map_err(|_| SvgError::InvalidValue(format!("bad hex color '{s}'")))?;
                let g = u8::from_str_radix(&hex[2..4], 16)
                    .map_err(|_| SvgError::InvalidValue(format!("bad hex color '{s}'")))?;
                let b = u8::from_str_radix(&hex[4..6], 16)
                    .map_err(|_| SvgError::InvalidValue(format!("bad hex color '{s}'")))?;
                return Ok(Color::from_rgba8(r, g, b, 255));
            }
            _ => return Err(SvgError::InvalidValue(format!("bad hex color '{s}'"))),
        }
    }
    if let Some(inner) = t.strip_prefix("rgb(").and_then(|v| v.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() != 3 {
            return Err(SvgError::InvalidValue(format!("bad rgb() color '{s}'")));
        }
        let mut ch = [0_u8; 3];
        for (idx, p) in parts.iter().enumerate() {
            let p = p.trim();
            if let Some(pct) = p.strip_suffix('%') {
                let v: f32 = pct
                    .trim()
                    .parse()
                    .map_err(|_| SvgError::InvalidValue(format!("bad rgb() channel '{p}'")))?;
                ch[idx] = ((v / 100.0).clamp(0.0, 1.0) * 255.0).round() as u8;
            } else {
                let v: f32 = p
                    .parse()
                    .map_err(|_| SvgError::InvalidValue(format!("bad rgb() channel '{p}'")))?;
                ch[idx] = v.clamp(0.0, 255.0).round() as u8;
            }
        }
        return Ok(Color::from_rgba8(ch[0], ch[1], ch[2], 255));
    }

    match t.to_ascii_lowercase().as_str() {
        "black" => Ok(Color::from_rgba8(0, 0, 0, 255)),
        "white" => Ok(Color::from_rgba8(255, 255, 255, 255)),
        "red" => Ok(Color::from_rgba8(255, 0, 0, 255)),
        "lime" => Ok(Color::from_rgba8(0, 255, 0, 255)),
        "green" => Ok(Color::from_rgba8(0, 128, 0, 255)),
        "blue" => Ok(Color::from_rgba8(0, 0, 255, 255)),
        "yellow" => Ok(Color::from_rgba8(255, 255, 0, 255)),
        "cyan" | "aqua" => Ok(Color::from_rgba8(0, 255, 255, 255)),
        "magenta" | "fuchsia" => Ok(Color::from_rgba8(255, 0, 255, 255)),
        "silver" => Ok(Color::from_rgba8(192, 192, 192, 255)),
        "gray" | "grey" => Ok(Color::from_rgba8(128, 128, 128, 255)),
        "maroon" => Ok(Color::from_rgba8(128, 0, 0, 255)),
        "olive" => Ok(Color::from_rgba8(128, 128, 0, 255)),
        "purple" => Ok(Color::from_rgba8(128, 0, 128, 255)),
        "teal" => Ok(Color::from_rgba8(0, 128, 128, 255)),
        "navy" => Ok(Color::from_rgba8(0, 0, 128, 255)),
        "orange" => Ok(Color::from_rgba8(255, 165, 0, 255)),
        "gold" => Ok(Color::from_rgba8(255, 215, 0, 255)),
        "pink" => Ok(Color::from_rgba8(255, 192, 203, 255)),
        "brown" => Ok(Color::from_rgba8(165, 42, 42, 255)),
        "coral" => Ok(Color::from_rgba8(255, 127, 80, 255)),
        "crimson" => Ok(Color::from_rgba8(220, 20, 60, 255)),
        "indigo" => Ok(Color::from_rgba8(75, 0, 130, 255)),
        "violet" => Ok(Color::from_rgba8(238, 130, 238, 255)),
        "steelblue" => Ok(Color::from_rgba8(70, 130, 180, 255)),
        "royalblue" => Ok(Color::from_rgba8(65, 105, 225, 255)),
        "forestgreen" => Ok(Color::from_rgba8(34, 139, 34, 255)),
        "transparent" => Ok(Color::TRANSPARENT),
        _ => Err(SvgError::InvalidValue(format!("unsupported color '{s}'"))),
    }
}

fn parse_url_id(s: &str) -> Option<String> {
    let t = s.trim();
    let inner = t.strip_prefix("url(")?.strip_suffix(')')?.trim();
    let id = inner.strip_prefix('#')?;
    if id.is_empty() {
        None
    } else {
        Some(id.to_owned())
    }
}

fn parse_paint_spec(s: &str) -> Result<PaintSpec, SvgError> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("none") {
        return Ok(PaintSpec::None);
    }
    if let Some(id) = parse_url_id(t) {
        return Ok(PaintSpec::Url(id));
    }
    Ok(PaintSpec::Solid(parse_color(t)?))
}

fn parse_transform(s: &str) -> Result<Matrix, SvgError> {
    let mut acc = Matrix::IDENTITY;
    let mut rest = s.trim();
    while !rest.is_empty() {
        let open = rest
            .find('(')
            .ok_or_else(|| SvgError::InvalidValue(format!("malformed transform '{s}'")))?;
        let close = rest
            .find(')')
            .ok_or_else(|| SvgError::InvalidValue(format!("malformed transform '{s}'")))?;
        if close < open {
            return Err(SvgError::InvalidValue(format!("malformed transform '{s}'")));
        }
        let kind = rest[..open].trim();
        let nums = parse_num_list(&rest[open + 1..close])?;
        let m = match kind {
            "matrix" => {
                if nums.len() != 6 {
                    return Err(SvgError::InvalidValue("matrix() expects 6 args".to_owned()));
                }
                Matrix::new(nums[0], nums[1], nums[2], nums[3], nums[4], nums[5])
            }
            "translate" => match nums.len() {
                1 => Matrix::translate(nums[0], 0.0),
                2 => Matrix::translate(nums[0], nums[1]),
                _ => return Err(SvgError::InvalidValue("translate() expects 1 or 2 args".to_owned())),
            },
            "scale" => match nums.len() {
                1 => Matrix::scale(nums[0], nums[0]),
                2 => Matrix::scale(nums[0], nums[1]),
                _ => return Err(SvgError::InvalidValue("scale() expects 1 or 2 args".to_owned())),
            },
            "rotate" => match nums.len() {
                1 => Matrix::rotate(nums[0].to_radians()),
                3 => Matrix::translate(nums[1], nums[2])
                    .multiply(Matrix::rotate(nums[0].to_radians()))
                    .multiply(Matrix::translate(-nums[1], -nums[2])),
                _ => return Err(SvgError::InvalidValue("rotate() expects 1 or 3 args".to_owned())),
            },
            "skewX" => {
                if nums.len() != 1 {
                    return Err(SvgError::InvalidValue("skewX() expects 1 arg".to_owned()));
                }
                Matrix::skew_x(nums[0].to_radians())
            }
            "skewY" => {
                if nums.len() != 1 {
                    return Err(SvgError::InvalidValue("skewY() expects 1 arg".to_owned()));
                }
                Matrix::skew_y(nums[0].to_radians())
            }
            other => return Err(SvgError::Unsupported(format!("transform:{other}"))),
        };
        acc = acc.multiply(m);
        rest = rest[close + 1..].trim_start_matches([',', ' ', '\t', '\r', '\n']);
    }
    Ok(acc)
}

struct PathScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PathScanner<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_sep(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || b == b',' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek_cmd(&mut self) -> Option<u8> {
        self.skip_sep();
        if self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphabetic() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            Some(b)
        } else {
            None
        }
    }

    fn has_number(&mut self) -> bool {
        self.skip_sep();
        if self.pos >= self.bytes.len() {
            return false;
        }
        let b = self.bytes[self.pos];
        b.is_ascii_digit() || b == b'+' || b == b'-' || b == b'.'
    }

    fn next_number(&mut self) -> Result<f32, SvgError> {
        self.skip_sep();
        let start = self.pos;
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-')
        {
            self.pos += 1;
        }
        let mut saw_digit = false;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            saw_digit = true;
            self.pos += 1;
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                saw_digit = true;
                self.pos += 1;
            }
        }
        if !saw_digit {
            return Err(SvgError::InvalidValue("expected number in path data".to_owned()));
        }
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos] == b'e' || self.bytes[self.pos] == b'E')
        {
            let exp_pos = self.pos;
            self.pos += 1;
            if self.pos < self.bytes.len()
                && (self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-')
            {
                self.pos += 1;
            }
            let mut exp_digits = false;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                exp_digits = true;
                self.pos += 1;
            }
            if !exp_digits {
                self.pos = exp_pos;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| SvgError::InvalidValue("invalid utf8 in path".to_owned()))?;
        let v: f32 = slice
            .parse()
            .map_err(|_| SvgError::InvalidValue(format!("bad path number '{slice}'")))?;
        if !v.is_finite() {
            return Err(SvgError::InvalidValue("non-finite path coordinate".to_owned()));
        }
        Ok(v)
    }

    fn next_flag(&mut self) -> Result<bool, SvgError> {
        self.skip_sep();
        if self.pos >= self.bytes.len() {
            return Err(SvgError::InvalidValue("unexpected end of arc flags".to_owned()));
        }
        match self.bytes[self.pos] {
            b'0' => {
                self.pos += 1;
                Ok(false)
            }
            b'1' => {
                self.pos += 1;
                Ok(true)
            }
            other => Err(SvgError::InvalidValue(format!(
                "invalid arc flag '{}'",
                other as char
            ))),
        }
    }
}

fn parse_path_data(d: &str) -> Result<Path, SvgError> {
    let mut sc = PathScanner::new(d);
    let mut path = Path::new();
    let mut cur = Point::new(0.0, 0.0);
    let mut sub_start = Point::new(0.0, 0.0);
    let mut last_cubic_cp: Option<Point> = None;
    let mut last_quad_cp: Option<Point> = None;
    let mut active_cmd: Option<u8> = None;

    loop {
        if let Some(c) = sc.peek_cmd() {
            active_cmd = Some(c);
        } else if sc.has_number() {
            active_cmd = match active_cmd {
                Some(b'M') => Some(b'L'),
                Some(b'm') => Some(b'l'),
                other => other,
            };
        } else {
            break;
        }

        let cmd = active_cmd.ok_or_else(|| SvgError::InvalidValue("missing path command".to_owned()))?;
        match cmd {
            b'M' | b'm' => {
                let x = sc.next_number()?;
                let y = sc.next_number()?;
                let p = if cmd == b'm' {
                    Point::new(cur.x + x, cur.y + y)
                } else {
                    Point::new(x, y)
                };
                path.move_to(p.x, p.y);
                cur = p;
                sub_start = p;
                last_cubic_cp = None;
                last_quad_cp = None;
            }
            b'L' | b'l' => {
                let x = sc.next_number()?;
                let y = sc.next_number()?;
                let p = if cmd == b'l' {
                    Point::new(cur.x + x, cur.y + y)
                } else {
                    Point::new(x, y)
                };
                path.line_to(p.x, p.y);
                cur = p;
                last_cubic_cp = None;
                last_quad_cp = None;
            }
            b'H' | b'h' => {
                let x = sc.next_number()?;
                let nx = if cmd == b'h' { cur.x + x } else { x };
                cur = Point::new(nx, cur.y);
                path.line_to(cur.x, cur.y);
                last_cubic_cp = None;
                last_quad_cp = None;
            }
            b'V' | b'v' => {
                let y = sc.next_number()?;
                let ny = if cmd == b'v' { cur.y + y } else { y };
                cur = Point::new(cur.x, ny);
                path.line_to(cur.x, cur.y);
                last_cubic_cp = None;
                last_quad_cp = None;
            }
            b'C' | b'c' => {
                let mut c1x = sc.next_number()?;
                let mut c1y = sc.next_number()?;
                let mut c2x = sc.next_number()?;
                let mut c2y = sc.next_number()?;
                let mut x = sc.next_number()?;
                let mut y = sc.next_number()?;
                if cmd == b'c' {
                    c1x += cur.x;
                    c1y += cur.y;
                    c2x += cur.x;
                    c2y += cur.y;
                    x += cur.x;
                    y += cur.y;
                }
                path.cubic_to(c1x, c1y, c2x, c2y, x, y);
                last_cubic_cp = Some(Point::new(c2x, c2y));
                last_quad_cp = None;
                cur = Point::new(x, y);
            }
            b'S' | b's' => {
                let c1 = match last_cubic_cp {
                    Some(prev) => Point::new(2.0 * cur.x - prev.x, 2.0 * cur.y - prev.y),
                    None => cur,
                };
                let mut c2x = sc.next_number()?;
                let mut c2y = sc.next_number()?;
                let mut x = sc.next_number()?;
                let mut y = sc.next_number()?;
                if cmd == b's' {
                    c2x += cur.x;
                    c2y += cur.y;
                    x += cur.x;
                    y += cur.y;
                }
                path.cubic_to(c1.x, c1.y, c2x, c2y, x, y);
                last_cubic_cp = Some(Point::new(c2x, c2y));
                last_quad_cp = None;
                cur = Point::new(x, y);
            }
            b'Q' | b'q' => {
                let mut cx = sc.next_number()?;
                let mut cy = sc.next_number()?;
                let mut x = sc.next_number()?;
                let mut y = sc.next_number()?;
                if cmd == b'q' {
                    cx += cur.x;
                    cy += cur.y;
                    x += cur.x;
                    y += cur.y;
                }
                path.quad_to(cx, cy, x, y);
                last_quad_cp = Some(Point::new(cx, cy));
                last_cubic_cp = None;
                cur = Point::new(x, y);
            }
            b'T' | b't' => {
                let c = match last_quad_cp {
                    Some(prev) => Point::new(2.0 * cur.x - prev.x, 2.0 * cur.y - prev.y),
                    None => cur,
                };
                let mut x = sc.next_number()?;
                let mut y = sc.next_number()?;
                if cmd == b't' {
                    x += cur.x;
                    y += cur.y;
                }
                path.quad_to(c.x, c.y, x, y);
                last_quad_cp = Some(c);
                last_cubic_cp = None;
                cur = Point::new(x, y);
            }
            b'A' | b'a' => {
                let rx = sc.next_number()?;
                let ry = sc.next_number()?;
                let rot = sc.next_number()?;
                let large = sc.next_flag()?;
                let sweep = sc.next_flag()?;
                let mut x = sc.next_number()?;
                let mut y = sc.next_number()?;
                if cmd == b'a' {
                    x += cur.x;
                    y += cur.y;
                }
                path.arc_to(rx, ry, rot, large, sweep, x, y);
                cur = Point::new(x, y);
                last_cubic_cp = None;
                last_quad_cp = None;
            }
            b'Z' | b'z' => {
                path.close();
                cur = sub_start;
                last_cubic_cp = None;
                last_quad_cp = None;
                active_cmd = None;
            }
            other => {
                return Err(SvgError::Unsupported(format!(
                    "path command '{}'",
                    other as char
                )));
            }
        }
    }
    path.validate()
        .map_err(|e| SvgError::InvalidValue(e.to_string()))?;
    Ok(path)
}

fn path_bbox(path: &Path) -> (f32, f32, f32, f32) {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut push_pt = |x: f32, y: f32| {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    };
    for cmd in &path.cmds {
        match *cmd {
            PathCmd::MoveTo { x, y } | PathCmd::LineTo { x, y } => push_pt(x, y),
            PathCmd::QuadTo { cx, cy, x, y } => {
                push_pt(cx, cy);
                push_pt(x, y);
            }
            PathCmd::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                push_pt(c1x, c1y);
                push_pt(c2x, c2y);
                push_pt(x, y);
            }
            PathCmd::ArcTo { x, y, .. } => push_pt(x, y),
            PathCmd::Close => {}
        }
    }
    if !min_x.is_finite() {
        return (0.0, 0.0, 1.0, 1.0);
    }
    (min_x, min_y, (max_x - min_x).max(1e-6), (max_y - min_y).max(1e-6))
}

fn rect_path(x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) -> Path {
    let mut p = Path::new();
    if w <= 0.0 || h <= 0.0 {
        return p;
    }
    let rx = rx.min(w * 0.5).max(0.0);
    let ry = ry.min(h * 0.5).max(0.0);
    if rx <= 1e-6 || ry <= 1e-6 {
        p.move_to(x, y);
        p.line_to(x + w, y);
        p.line_to(x + w, y + h);
        p.line_to(x, y + h);
        p.close();
        return p;
    }
    p.move_to(x + rx, y);
    p.line_to(x + w - rx, y);
    p.arc_to(rx, ry, 0.0, false, true, x + w, y + ry);
    p.line_to(x + w, y + h - ry);
    p.arc_to(rx, ry, 0.0, false, true, x + w - rx, y + h);
    p.line_to(x + rx, y + h);
    p.arc_to(rx, ry, 0.0, false, true, x, y + h - ry);
    p.line_to(x, y + ry);
    p.arc_to(rx, ry, 0.0, false, true, x + rx, y);
    p.close();
    p
}

fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Path {
    let mut p = Path::new();
    if rx <= 0.0 || ry <= 0.0 {
        return p;
    }
    // 8-cubic circle/ellipse approximation (45 deg segments, radial error < 2e-5 * r).
    const SEGMENTS: usize = 8;
    let delta = std::f32::consts::TAU / (SEGMENTS as f32);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();
    p.move_to(cx + rx, cy);
    for i in 0..SEGMENTS {
        let t1 = (i as f32) * delta;
        let t2 = ((i + 1) as f32) * delta;
        let (s1, c1) = t1.sin_cos();
        let (s2, c2) = t2.sin_cos();
        let cp1x = cx + rx * (c1 - alpha * s1);
        let cp1y = cy + ry * (s1 + alpha * c1);
        let cp2x = cx + rx * (c2 + alpha * s2);
        let cp2y = cy + ry * (s2 - alpha * c2);
        let ex = cx + rx * c2;
        let ey = cy + ry * s2;
        p.cubic_to(cp1x, cp1y, cp2x, cp2y, ex, ey);
    }
    p.close();
    p
}

fn apply_style_attrs(
    style: &mut StyleState,
    attrs: &[(String, String)],
    allowed_geom: &[&str],
    el_name: &str,
) -> Result<(), SvgError> {
    for (k, v) in attrs {
        match k.as_str() {
            "id" => {}
            "transform" => {
                style.transform = style.transform.multiply(parse_transform(v)?);
            }
            "fill" => style.fill = parse_paint_spec(v)?,
            "stroke" => style.stroke = parse_paint_spec(v)?,
            "stroke-width" => {
                let w = parse_len(v, 1.0)?;
                if w < 0.0 {
                    return Err(SvgError::InvalidValue("negative stroke-width".to_owned()));
                }
                style.stroke_width = w;
            }
            "stroke-linecap" => {
                style.stroke_cap = match v.trim() {
                    "butt" => LineCap::Butt,
                    "square" => LineCap::Square,
                    "round" => LineCap::Round,
                    other => return Err(SvgError::InvalidValue(format!("stroke-linecap '{other}'"))),
                };
            }
            "stroke-linejoin" => {
                style.stroke_join = match v.trim() {
                    "miter" => LineJoin::Miter,
                    "bevel" => LineJoin::Bevel,
                    "round" => LineJoin::Round,
                    other => return Err(SvgError::InvalidValue(format!("stroke-linejoin '{other}'"))),
                };
            }
            "stroke-miterlimit" => {
                let ml = parse_len(v, 1.0)?;
                if ml < 1.0 {
                    return Err(SvgError::InvalidValue("stroke-miterlimit must be >= 1".to_owned()));
                }
                style.miter_limit = ml;
            }
            "fill-rule" => {
                style.fill_rule = match v.trim() {
                    "nonzero" => FillRule::NonZero,
                    "evenodd" => FillRule::EvenOdd,
                    other => return Err(SvgError::InvalidValue(format!("fill-rule '{other}'"))),
                };
            }
            "opacity" => {
                style.opacity = parse_len(v, 1.0)?.clamp(0.0, 1.0);
            }
            "fill-opacity" => {
                style.fill_opacity = parse_len(v, 1.0)?.clamp(0.0, 1.0);
            }
            "stroke-opacity" => {
                style.stroke_opacity = parse_len(v, 1.0)?.clamp(0.0, 1.0);
            }
            "clip-path" => {
                if v.trim() == "none" {
                    style.clip = None;
                } else {
                    let id = parse_url_id(v)
                        .ok_or_else(|| SvgError::InvalidValue(format!("bad clip-path '{v}'")))?;
                    style.clip = Some(id);
                }
            }
            other => {
                if allowed_geom.contains(&other) {
                    continue;
                }
                if el_name == "svg"
                    && matches!(other, "xmlns" | "xmlns:xlink" | "version" | "viewBox" | "width" | "height")
                {
                    continue;
                }
                return Err(SvgError::Unsupported(format!("attribute:{other}")));
            }
        }
    }
    Ok(())
}

fn find_attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn shape_path(
    name: &str,
    attrs: &[(String, String)],
    canvas_w: f32,
    canvas_h: f32,
) -> Result<(Path, bool), SvgError> {
    match name {
        "path" => {
            let d = find_attr(attrs, "d")
                .ok_or_else(|| SvgError::InvalidValue("<path> missing 'd'".to_owned()))?;
            Ok((parse_path_data(d)?, true))
        }
        "rect" => {
            let x = find_attr(attrs, "x").map(|v| parse_len(v, canvas_w)).transpose()?.unwrap_or(0.0);
            let y = find_attr(attrs, "y").map(|v| parse_len(v, canvas_h)).transpose()?.unwrap_or(0.0);
            let w = find_attr(attrs, "width").map(|v| parse_len(v, canvas_w)).transpose()?.unwrap_or(0.0);
            let h = find_attr(attrs, "height").map(|v| parse_len(v, canvas_h)).transpose()?.unwrap_or(0.0);
            let rx_opt = find_attr(attrs, "rx").map(|v| parse_len(v, canvas_w)).transpose()?;
            let ry_opt = find_attr(attrs, "ry").map(|v| parse_len(v, canvas_h)).transpose()?;
            let (rx, ry) = match (rx_opt, ry_opt) {
                (Some(a), Some(b)) => (a, b),
                (Some(a), None) => (a, a),
                (None, Some(b)) => (b, b),
                (None, None) => (0.0, 0.0),
            };
            Ok((rect_path(x, y, w, h, rx, ry), true))
        }
        "circle" => {
            let cx = find_attr(attrs, "cx").map(|v| parse_len(v, canvas_w)).transpose()?.unwrap_or(0.0);
            let cy = find_attr(attrs, "cy").map(|v| parse_len(v, canvas_h)).transpose()?.unwrap_or(0.0);
            let r = find_attr(attrs, "r").map(|v| parse_len(v, canvas_w)).transpose()?.unwrap_or(0.0);
            Ok((ellipse_path(cx, cy, r, r), true))
        }
        "ellipse" => {
            let cx = find_attr(attrs, "cx").map(|v| parse_len(v, canvas_w)).transpose()?.unwrap_or(0.0);
            let cy = find_attr(attrs, "cy").map(|v| parse_len(v, canvas_h)).transpose()?.unwrap_or(0.0);
            let rx = find_attr(attrs, "rx").map(|v| parse_len(v, canvas_w)).transpose()?.unwrap_or(0.0);
            let ry = find_attr(attrs, "ry").map(|v| parse_len(v, canvas_h)).transpose()?.unwrap_or(0.0);
            Ok((ellipse_path(cx, cy, rx, ry), true))
        }
        "line" => {
            let x1 = find_attr(attrs, "x1").map(|v| parse_len(v, canvas_w)).transpose()?.unwrap_or(0.0);
            let y1 = find_attr(attrs, "y1").map(|v| parse_len(v, canvas_h)).transpose()?.unwrap_or(0.0);
            let x2 = find_attr(attrs, "x2").map(|v| parse_len(v, canvas_w)).transpose()?.unwrap_or(0.0);
            let y2 = find_attr(attrs, "y2").map(|v| parse_len(v, canvas_h)).transpose()?.unwrap_or(0.0);
            let mut p = Path::new();
            p.move_to(x1, y1);
            p.line_to(x2, y2);
            Ok((p, false))
        }
        "polyline" | "polygon" => {
            let pts_str = find_attr(attrs, "points")
                .ok_or_else(|| SvgError::InvalidValue(format!("<{name}> missing 'points'")))?;
            let nums = parse_num_list(pts_str)?;
            if !nums.len().is_multiple_of(2) {
                return Err(SvgError::InvalidValue("odd coordinate count in points".to_owned()));
            }
            let mut p = Path::new();
            for (idx, pair) in nums.as_chunks::<2>().0.iter().enumerate() {
                if idx == 0 {
                    p.move_to(pair[0], pair[1]);
                } else {
                    p.line_to(pair[0], pair[1]);
                }
            }
            if name == "polygon" && !nums.is_empty() {
                p.close();
            }
            Ok((p, true))
        }
        other => Err(SvgError::Unsupported(other.to_owned())),
    }
}

/// Parses an SVG 1.1 subset document into a [`Scene`] display list.
pub fn parse_svg(svg: &str) -> Result<Scene, SvgError> {
    let nodes = tokenize_xml(svg)?;
    if nodes.is_empty() {
        return Err(SvgError::Syntax("empty SVG document".to_owned()));
    }

    let mut stack: Vec<(String, StyleState)> = Vec::new();
    let mut grad_protos: HashMap<String, GradProto> = HashMap::new();
    let mut active_grad: Option<GradProto> = None;
    let mut active_clip_id: Option<String> = None;
    let mut in_defs = 0_usize;
    let mut seq = 0_usize;

    let mut scene = Scene::new(256, 256, Color::TRANSPARENT);
    let mut root_seen = false;
    let mut resolved_grads: HashMap<String, String> = HashMap::new();
    let mut declared_clips: HashMap<String, bool> = HashMap::new();

    for node in nodes {
        match node {
            XmlNode::Open {
                name,
                attrs,
                self_closing,
            } => {
                if !root_seen {
                    if name != "svg" {
                        return Err(SvgError::Syntax(format!("expected <svg> root, found <{name}>")));
                    }
                    root_seen = true;
                    let w = find_attr(&attrs, "width")
                        .map(|v| parse_len(v, 256.0))
                        .transpose()?
                        .unwrap_or(256.0);
                    let h = find_attr(&attrs, "height")
                        .map(|v| parse_len(v, 256.0))
                        .transpose()?
                        .unwrap_or(256.0);
                    let (cw, ch) = if let Some(vb) = find_attr(&attrs, "viewBox") {
                        let nums = parse_num_list(vb)?;
                        if nums.len() != 4 || nums[2] <= 0.0 || nums[3] <= 0.0 {
                            return Err(SvgError::InvalidValue("invalid viewBox".to_owned()));
                        }
                        let out_w = if find_attr(&attrs, "width").is_some() { w } else { nums[2] };
                        let out_h = if find_attr(&attrs, "height").is_some() { h } else { nums[3] };
                        scene.width = out_w.round().max(1.0) as u32;
                        scene.height = out_h.round().max(1.0) as u32;
                        let sx = out_w / nums[2];
                        let sy = out_h / nums[3];
                        let s = sx.min(sy);
                        let tx = (out_w - nums[2] * s) * 0.5 - nums[0] * s;
                        let ty = (out_h - nums[3] * s) * 0.5 - nums[1] * s;
                        let mut root_style = StyleState {
                            transform: Matrix::translate(tx, ty).multiply(Matrix::scale(s, s)),
                            ..StyleState::default()
                        };
                        apply_style_attrs(&mut root_style, &attrs, &[], "svg")?;
                        if !self_closing {
                            stack.push((name, root_style));
                        }
                        continue;
                    } else {
                        (w, h)
                    };
                    scene.width = cw.round().max(1.0) as u32;
                    scene.height = ch.round().max(1.0) as u32;
                    let mut root_style = StyleState::default();
                    apply_style_attrs(&mut root_style, &attrs, &[], "svg")?;
                    if !self_closing {
                        stack.push((name, root_style));
                    }
                    continue;
                }

                let parent_style = stack
                    .last()
                    .map(|(_, s)| s.clone())
                    .unwrap_or_default();

                match name.as_str() {
                    "defs" => {
                        if !self_closing {
                            in_defs += 1;
                            stack.push((name, parent_style));
                        }
                    }
                    "g" => {
                        let mut st = parent_style;
                        apply_style_attrs(&mut st, &attrs, &[], "g")?;
                        if !self_closing {
                            stack.push((name, st));
                        }
                    }
                    "linearGradient" | "radialGradient" => {
                        for (k, _) in &attrs {
                            if !matches!(
                                k.as_str(),
                                "id" | "x1"
                                    | "y1"
                                    | "x2"
                                    | "y2"
                                    | "cx"
                                    | "cy"
                                    | "r"
                                    | "fx"
                                    | "fy"
                                    | "gradientUnits"
                                    | "gradientTransform"
                                    | "spreadMethod"
                            ) {
                                return Err(SvgError::Unsupported(format!("attribute:{k}")));
                            }
                        }
                        let id = find_attr(&attrs, "id")
                            .ok_or_else(|| SvgError::InvalidValue("gradient missing id".to_owned()))?
                            .to_owned();
                        let units = match find_attr(&attrs, "gradientUnits") {
                            None | Some("objectBoundingBox") => GradientUnits::ObjectBoundingBox,
                            Some("userSpaceOnUse") => GradientUnits::UserSpaceOnUse,
                            Some(other) => {
                                return Err(SvgError::InvalidValue(format!(
                                    "unknown gradientUnits '{other}'"
                                )));
                            }
                        };
                        let spread = match find_attr(&attrs, "spreadMethod") {
                            None | Some("pad") => SpreadMode::Pad,
                            Some("reflect") => SpreadMode::Reflect,
                            Some("repeat") => SpreadMode::Repeat,
                            Some(other) => {
                                return Err(SvgError::InvalidValue(format!(
                                    "unknown spreadMethod '{other}'"
                                )));
                            }
                        };
                        let transform = find_attr(&attrs, "gradientTransform")
                            .map(parse_transform)
                            .transpose()?
                            .unwrap_or(Matrix::IDENTITY);
                        let kind = if name == "linearGradient" {
                            GradKind::Linear {
                                x1: find_attr(&attrs, "x1").map(parse_grad_coord).transpose()?.unwrap_or(0.0),
                                y1: find_attr(&attrs, "y1").map(parse_grad_coord).transpose()?.unwrap_or(0.0),
                                x2: find_attr(&attrs, "x2").map(parse_grad_coord).transpose()?.unwrap_or(1.0),
                                y2: find_attr(&attrs, "y2").map(parse_grad_coord).transpose()?.unwrap_or(0.0),
                            }
                        } else {
                            GradKind::Radial {
                                cx: find_attr(&attrs, "cx").map(parse_grad_coord).transpose()?.unwrap_or(0.5),
                                cy: find_attr(&attrs, "cy").map(parse_grad_coord).transpose()?.unwrap_or(0.5),
                                r: find_attr(&attrs, "r").map(parse_grad_coord).transpose()?.unwrap_or(0.5),
                                fx: find_attr(&attrs, "fx").map(parse_grad_coord).transpose()?,
                                fy: find_attr(&attrs, "fy").map(parse_grad_coord).transpose()?,
                            }
                        };
                        let proto = GradProto {
                            id: id.clone(),
                            kind,
                            units,
                            spread,
                            transform,
                            stops: Vec::new(),
                        };
                        if self_closing {
                            grad_protos.insert(id, proto);
                        } else {
                            active_grad = Some(proto);
                            stack.push((name, parent_style));
                        }
                    }
                    "stop" => {
                        for (k, _) in &attrs {
                            if !matches!(k.as_str(), "offset" | "stop-color" | "stop-opacity") {
                                return Err(SvgError::Unsupported(format!("attribute:{k}")));
                            }
                        }
                        let g = active_grad.as_mut().ok_or_else(|| {
                            SvgError::Syntax("<stop> outside gradient".to_owned())
                        })?;
                        let offset = find_attr(&attrs, "offset")
                            .map(parse_grad_coord)
                            .transpose()?
                            .unwrap_or(0.0)
                            .clamp(0.0, 1.0);
                        let mut color = find_attr(&attrs, "stop-color")
                            .map(parse_color)
                            .transpose()?
                            .unwrap_or(Color::BLACK);
                        if let Some(op) = find_attr(&attrs, "stop-opacity") {
                            color.a *= parse_len(op, 1.0)?.clamp(0.0, 1.0);
                        }
                        g.stops.push(GradientStop { offset, color });
                        if !self_closing {
                            stack.push((name, parent_style));
                        }
                    }
                    "clipPath" => {
                        let mut st = parent_style;
                        apply_style_attrs(&mut st, &attrs, &["clipPathUnits"], "clipPath")?;
                        if let Some(u) = find_attr(&attrs, "clipPathUnits") {
                            if u != "userSpaceOnUse" {
                                return Err(SvgError::Unsupported(format!("clipPathUnits:{u}")));
                            }
                        }
                        let id = find_attr(&attrs, "id")
                            .ok_or_else(|| SvgError::InvalidValue("<clipPath> missing id".to_owned()))?
                            .to_owned();
                        if !self_closing {
                            active_clip_id = Some(id);
                            stack.push((name, st));
                        }
                    }
                    "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" => {
                        let allowed: &[&str] = match name.as_str() {
                            "path" => &["d"],
                            "rect" => &["x", "y", "width", "height", "rx", "ry"],
                            "circle" => &["cx", "cy", "r"],
                            "ellipse" => &["cx", "cy", "rx", "ry"],
                            "line" => &["x1", "y1", "x2", "y2"],
                            "polyline" | "polygon" => &["points"],
                            _ => &[],
                        };
                        let mut st = parent_style;
                        apply_style_attrs(&mut st, &attrs, allowed, &name)?;
                        let (path, can_fill) =
                            shape_path(&name, &attrs, scene.width as f32, scene.height as f32)?;
                        if !self_closing {
                            stack.push((name.clone(), st.clone()));
                        }

                        if let Some(clip_id) = active_clip_id.as_ref() {
                            if !declared_clips.contains_key(clip_id) {
                                scene.clips.push(ClipDef {
                                    id: clip_id.clone(),
                                    fill_rule: st.fill_rule,
                                    parent_clip: st.clip.clone(),
                                    transform: st.transform,
                                    path,
                                });
                                declared_clips.insert(clip_id.clone(), true);
                            }
                            continue;
                        }
                        if in_defs > 0 {
                            continue;
                        }

                        let resolve_paint = |spec: &PaintSpec,
                                             scene_grads: &mut Vec<GradientDef>,
                                             resolved_map: &mut HashMap<String, String>,
                                             shape_path_ref: &Path,
                                             shape_xform: Matrix,
                                             seq_num: usize|
                         -> Result<Option<PaintRef>, SvgError> {
                            match spec {
                                PaintSpec::None => Ok(None),
                                PaintSpec::Solid(c) => Ok(Some(PaintRef::Solid(*c))),
                                PaintSpec::Url(gid) => {
                                    let proto = grad_protos.get(gid).ok_or_else(|| {
                                        SvgError::InvalidValue(format!("unknown gradient '{gid}'"))
                                    })?;
                                    let inst_id = format!("{gid}__{seq_num}");
                                    let (bx, by, bw, bh) = path_bbox(shape_path_ref);
                                    let grad_matrix = match proto.units {
                                        GradientUnits::UserSpaceOnUse => {
                                            shape_xform.multiply(proto.transform)
                                        }
                                        GradientUnits::ObjectBoundingBox => shape_xform
                                            .multiply(Matrix::new(bw, 0.0, 0.0, bh, bx, by))
                                            .multiply(proto.transform),
                                    };
                                    let stops = if proto.stops.is_empty() {
                                        vec![GradientStop {
                                            offset: 0.0,
                                            color: Color::BLACK,
                                        }]
                                    } else {
                                        proto.stops.clone()
                                    };
                                    let paint = match proto.kind {
                                        GradKind::Linear { x1, y1, x2, y2 } => Paint::LinearGradient {
                                            x1,
                                            y1,
                                            x2,
                                            y2,
                                            spread: proto.spread,
                                            stops,
                                            transform: grad_matrix,
                                        },
                                        GradKind::Radial { cx, cy, r, fx, fy } => {
                                            Paint::RadialGradient {
                                                cx,
                                                cy,
                                                r,
                                                fx: fx.unwrap_or(cx),
                                                fy: fy.unwrap_or(cy),
                                                spread: proto.spread,
                                                stops,
                                                transform: grad_matrix,
                                            }
                                        }
                                    };
                                    paint
                                        .validate()
                                        .map_err(|e| SvgError::InvalidValue(e.to_string()))?;
                                    scene_grads.push(GradientDef {
                                        id: inst_id.clone(),
                                        paint,
                                    });
                                    resolved_map.insert(gid.clone(), inst_id.clone());
                                    Ok(Some(PaintRef::Gradient(inst_id)))
                                }
                            }
                        };

                        if can_fill {
                            if let Some(paint_ref) = resolve_paint(
                                &st.fill,
                                &mut scene.gradients,
                                &mut resolved_grads,
                                &path,
                                st.transform,
                                seq,
                            )? {
                                seq += 1;
                                scene.commands.push(DrawCmd::Fill {
                                    id: format!("s{seq}"),
                                    paint: paint_ref,
                                    fill_rule: st.fill_rule,
                                    opacity: (st.opacity * st.fill_opacity).clamp(0.0, 1.0),
                                    clip: st.clip.clone(),
                                    transform: st.transform,
                                    path: path.clone(),
                                });
                            }
                        }

                        if st.stroke_width > 0.0 {
                            if let Some(paint_ref) = resolve_paint(
                                &st.stroke,
                                &mut scene.gradients,
                                &mut resolved_grads,
                                &path,
                                st.transform,
                                seq,
                            )? {
                                seq += 1;
                                scene.commands.push(DrawCmd::Stroke {
                                    id: format!("s{seq}"),
                                    paint: paint_ref,
                                    style: StrokeStyle {
                                        width: st.stroke_width,
                                        cap: st.stroke_cap,
                                        join: st.stroke_join,
                                        miter_limit: st.miter_limit,
                                    },
                                    opacity: (st.opacity * st.stroke_opacity).clamp(0.0, 1.0),
                                    clip: st.clip.clone(),
                                    transform: st.transform,
                                    path,
                                });
                            }
                        }
                    }
                    other => return Err(SvgError::Unsupported(other.to_owned())),
                }
            }
            XmlNode::Close(name) => {
                let (open_name, _) = stack
                    .pop()
                    .ok_or_else(|| SvgError::Syntax(format!("unexpected </{name}>")))?;
                if open_name != name {
                    return Err(SvgError::Syntax(format!(
                        "mismatched tag </{name}> for <{open_name}>"
                    )));
                }
                match name.as_str() {
                    "defs" => in_defs = in_defs.saturating_sub(1),
                    "linearGradient" | "radialGradient" => {
                        if let Some(proto) = active_grad.take() {
                            grad_protos.insert(proto.id.clone(), proto);
                        }
                    }
                    "clipPath" => active_clip_id = None,
                    _ => {}
                }
            }
        }
    }

    if !root_seen {
        return Err(SvgError::Syntax("missing <svg> root".to_owned()));
    }
    Ok(scene)
}
