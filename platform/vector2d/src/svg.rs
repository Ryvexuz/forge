//! SVG 1.1 subset parser producing [`Scene`] display lists.
//!
//! Any element or attribute outside the documented subset returns
//! [`SvgError::Unsupported`] rather than being silently ignored.

use std::collections::HashMap;
use std::fmt;

use crate::flatten::flatten;
use crate::geom::{Matrix, Point, Polyline};
use crate::paint::{Color, GradientStop, Paint, SpreadMode};
use crate::path::{FillRule, Path, PathCmd};
use crate::render::DEFAULT_FLATTEN_TOLERANCE;
use crate::scene::{ClipDef, DrawCmd, GradientDef, PaintRef, Scene};
use crate::stroke::{DashPattern, LineCap, LineJoin, StrokeStyle, dash_polyline};

const MAX_GRAD_DEPTH: usize = 32;
const MAX_USE_DEPTH: usize = 32;
const MAX_USE_EXPANSIONS: usize = 65_536;
const MAX_CLIP_DEPTH: usize = 32;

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
    stroke_dasharray: Option<Vec<f32>>,
    stroke_dashoffset: f32,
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
            stroke_dasharray: None,
            stroke_dashoffset: 0.0,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipUnits {
    UserSpaceOnUse,
    ObjectBoundingBox,
}

#[derive(Debug, Clone)]
struct ClipProto {
    id: String,
    units: ClipUnits,
    fill_rule: FillRule,
    parent_clip: Option<String>,
    clip_transform: Matrix,
    child_transform: Matrix,
    path: Path,
}

#[derive(Debug, Clone)]
enum GradKind {
    Linear {
        x1: Option<f32>,
        y1: Option<f32>,
        x2: Option<f32>,
        y2: Option<f32>,
    },
    Radial {
        cx: Option<f32>,
        cy: Option<f32>,
        r: Option<f32>,
        fx: Option<f32>,
        fy: Option<f32>,
    },
}

#[derive(Debug, Clone)]
struct GradProto {
    href: Option<String>,
    kind: GradKind,
    units: Option<GradientUnits>,
    spread: Option<SpreadMode>,
    transform: Option<Matrix>,
    stops: Vec<GradientStop>,
}

enum ResolvedGradKind {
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
        fx: f32,
        fy: f32,
    },
}

struct ResolvedGrad {
    kind: ResolvedGradKind,
    units: GradientUnits,
    spread: SpreadMode,
    transform: Matrix,
    stops: Vec<GradientStop>,
}

#[derive(Debug, Clone)]
struct XmlElem {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlElem>,
}

fn build_elem_tree(nodes: Vec<XmlNode>) -> Result<XmlElem, SvgError> {
    let mut stack: Vec<XmlElem> = Vec::new();
    let mut root: Option<XmlElem> = None;

    for node in nodes {
        match node {
            XmlNode::Open {
                name,
                attrs,
                self_closing,
            } => {
                if stack.is_empty() {
                    if root.is_some() {
                        return Err(SvgError::Syntax(format!(
                            "unexpected root element <{name}> after <svg>"
                        )));
                    }
                    if name != "svg" {
                        return Err(SvgError::Syntax(format!(
                            "expected <svg> root, found <{name}>"
                        )));
                    }
                }
                let elem = XmlElem {
                    name,
                    attrs,
                    children: Vec::new(),
                };
                if self_closing {
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(elem);
                    } else {
                        root = Some(elem);
                    }
                } else {
                    stack.push(elem);
                }
            }
            XmlNode::Close(name) => {
                let open = stack
                    .pop()
                    .ok_or_else(|| SvgError::Syntax(format!("unexpected </{name}>")))?;
                if open.name != name {
                    return Err(SvgError::Syntax(format!(
                        "mismatched tag </{name}> for <{}>",
                        open.name
                    )));
                }
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(open);
                } else {
                    root = Some(open);
                }
            }
        }
    }

    if let Some(unclosed) = stack.last() {
        return Err(SvgError::Syntax(format!("unclosed tag <{}>", unclosed.name)));
    }
    root.ok_or_else(|| SvgError::Syntax("missing <svg> root".to_owned()))
}

fn parse_len(s: &str, ref_dim: f32) -> Result<f32, SvgError> {
    let t = s.trim();
    if let Some(pct) = t.strip_suffix('%') {
        let v: f32 = pct
            .trim()
            .parse()
            .map_err(|_| SvgError::InvalidValue(format!("invalid percentage '{s}'")))?;
        if !v.is_finite() {
            return Err(SvgError::InvalidValue(format!("non-finite number '{s}'")));
        }
        let scaled = (v / 100.0) * ref_dim;
        if !scaled.is_finite() {
            return Err(SvgError::InvalidValue(format!("non-finite number '{s}'")));
        }
        return Ok(scaled);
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

fn parse_dash_array(s: &str, ref_dim: f32) -> Result<Option<Vec<f32>>, SvgError> {
    let t = s.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let mut out = Vec::new();
    for part in t.split([',', ' ', '\t', '\r', '\n']) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let v = parse_len(p, ref_dim)?;
        if !v.is_finite() {
            return Err(SvgError::InvalidValue(format!(
                "non-finite stroke-dasharray value '{p}'"
            )));
        }
        if v < 0.0 {
            return Err(SvgError::InvalidValue(format!(
                "negative stroke-dasharray value '{p}'"
            )));
        }
        out.push(v);
    }
    if out.is_empty() {
        return Ok(None);
    }
    let sum: f32 = out.iter().copied().sum();
    if !sum.is_finite() || sum <= 0.0 {
        return Err(SvgError::InvalidValue(
            "stroke-dasharray sum must be finite and > 0".to_owned(),
        ));
    }
    Ok(Some(out))
}

fn parse_href_id(attrs: &[(String, String)]) -> Result<Option<String>, SvgError> {
    let raw = find_attr(attrs, "href").or_else(|| find_attr(attrs, "xlink:href"));
    match raw {
        None => Ok(None),
        Some(s) => {
            let t = s.trim();
            let id = t.strip_prefix('#').ok_or_else(|| {
                SvgError::InvalidValue(format!("href must start with '#', got '{s}'"))
            })?;
            if id.is_empty() {
                return Err(SvgError::InvalidValue(format!("empty href target '{s}'")));
            }
            Ok(Some(id.to_owned()))
        }
    }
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

fn raw_path_bbox(path: &Path) -> Option<(f32, f32, f32, f32)> {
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
        return None;
    }
    Some((min_x, min_y, max_x - min_x, max_y - min_y))
}

fn path_bbox(path: &Path) -> (f32, f32, f32, f32) {
    match raw_path_bbox(path) {
        Some((bx, by, bw, bh)) => (bx, by, bw.max(1e-6), bh.max(1e-6)),
        None => (0.0, 0.0, 1.0, 1.0),
    }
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
    dash_ref_dim: f32,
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
            "stroke-dasharray" => {
                style.stroke_dasharray = parse_dash_array(v, dash_ref_dim)?;
            }
            "stroke-dashoffset" => {
                style.stroke_dashoffset = parse_len(v, dash_ref_dim)?;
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

fn resolve_gradient_proto(
    id: &str,
    grad_protos: &HashMap<String, GradProto>,
) -> Result<ResolvedGrad, SvgError> {
    let mut visited: Vec<&str> = Vec::new();
    let mut chain: Vec<&GradProto> = Vec::new();
    let mut cur = id;

    loop {
        if visited.contains(&cur) {
            return Err(SvgError::InvalidValue(format!(
                "cyclic gradient href involving '{cur}'"
            )));
        }
        if visited.len() > MAX_GRAD_DEPTH {
            return Err(SvgError::InvalidValue(format!(
                "gradient href chain depth limit ({MAX_GRAD_DEPTH}) exceeded"
            )));
        }
        let proto = grad_protos
            .get(cur)
            .ok_or_else(|| SvgError::InvalidValue(format!("unknown gradient '{cur}'")))?;
        visited.push(cur);
        chain.push(proto);
        match proto.href.as_deref() {
            Some(next) => cur = next,
            None => break,
        }
    }

    let units = chain
        .iter()
        .find_map(|p| p.units)
        .unwrap_or(GradientUnits::ObjectBoundingBox);
    let spread = chain
        .iter()
        .find_map(|p| p.spread)
        .unwrap_or(SpreadMode::Pad);
    let transform = chain
        .iter()
        .find_map(|p| p.transform)
        .unwrap_or(Matrix::IDENTITY);
    let stops = chain
        .iter()
        .find(|p| !p.stops.is_empty())
        .map(|p| p.stops.clone())
        .unwrap_or_default();

    let kind = match chain[0].kind {
        GradKind::Linear { .. } => {
            let mut x1 = None;
            let mut y1 = None;
            let mut x2 = None;
            let mut y2 = None;
            for p in &chain {
                if let GradKind::Linear {
                    x1: px1,
                    y1: py1,
                    x2: px2,
                    y2: py2,
                } = p.kind
                {
                    if x1.is_none() {
                        x1 = px1;
                    }
                    if y1.is_none() {
                        y1 = py1;
                    }
                    if x2.is_none() {
                        x2 = px2;
                    }
                    if y2.is_none() {
                        y2 = py2;
                    }
                }
            }
            ResolvedGradKind::Linear {
                x1: x1.unwrap_or(0.0),
                y1: y1.unwrap_or(0.0),
                x2: x2.unwrap_or(1.0),
                y2: y2.unwrap_or(0.0),
            }
        }
        GradKind::Radial { .. } => {
            let mut cx = None;
            let mut cy = None;
            let mut r = None;
            let mut fx = None;
            let mut fy = None;
            for p in &chain {
                if let GradKind::Radial {
                    cx: pcx,
                    cy: pcy,
                    r: pr,
                    fx: pfx,
                    fy: pfy,
                } = p.kind
                {
                    if cx.is_none() {
                        cx = pcx;
                    }
                    if cy.is_none() {
                        cy = pcy;
                    }
                    if r.is_none() {
                        r = pr;
                    }
                    if fx.is_none() {
                        fx = pfx;
                    }
                    if fy.is_none() {
                        fy = pfy;
                    }
                }
            }
            let resolved_cx = cx.unwrap_or(0.5);
            let resolved_cy = cy.unwrap_or(0.5);
            ResolvedGradKind::Radial {
                cx: resolved_cx,
                cy: resolved_cy,
                r: r.unwrap_or(0.5),
                fx: fx.unwrap_or(resolved_cx),
                fy: fy.unwrap_or(resolved_cy),
            }
        }
    };

    Ok(ResolvedGrad {
        kind,
        units,
        spread,
        transform,
        stops,
    })
}

fn polylines_to_path(polylines: &[Polyline]) -> Path {
    let mut path = Path::new();
    for poly in polylines {
        if poly.points.is_empty() {
            continue;
        }
        path.move_to(poly.points[0].x, poly.points[0].y);
        for pt in &poly.points[1..] {
            path.line_to(pt.x, pt.y);
        }
        if poly.closed {
            path.close();
        }
    }
    path
}

fn shape_allowed_attrs(name: &str) -> &'static [&'static str] {
    match name {
        "path" => &["d"],
        "rect" => &["x", "y", "width", "height", "rx", "ry"],
        "circle" => &["cx", "cy", "r"],
        "ellipse" => &["cx", "cy", "rx", "ry"],
        "line" => &["x1", "y1", "x2", "y2"],
        "polyline" | "polygon" => &["points"],
        _ => &[],
    }
}

fn is_shape_elem(name: &str) -> bool {
    matches!(
        name,
        "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon"
    )
}

struct CollectCtx<'a> {
    canvas_w: f32,
    canvas_h: f32,
    dash_ref_dim: f32,
    grad_protos: HashMap<String, GradProto>,
    clip_protos: HashMap<String, ClipProto>,
    elem_by_id: HashMap<String, &'a XmlElem>,
}

fn collect_defs<'a>(
    elem: &'a XmlElem,
    parent_transform: Matrix,
    parent_style: &StyleState,
    ctx: &mut CollectCtx<'a>,
) -> Result<(), SvgError> {
    match elem.name.as_str() {
        "defs" => {
            for child in &elem.children {
                collect_defs(child, parent_transform, parent_style, ctx)?;
            }
        }
        "g" => {
            if let Some(id) = find_attr(&elem.attrs, "id") {
                ctx.elem_by_id.insert(id.to_owned(), elem);
            }
            let mut st = parent_style.clone();
            apply_style_attrs(&mut st, &elem.attrs, &[], "g", ctx.dash_ref_dim)?;
            for child in &elem.children {
                collect_defs(child, st.transform, &st, ctx)?;
            }
        }
        "use" => {
            if let Some(id) = find_attr(&elem.attrs, "id") {
                ctx.elem_by_id.insert(id.to_owned(), elem);
            }
        }
        "linearGradient" | "radialGradient" => {
            for (k, _) in &elem.attrs {
                if !matches!(
                    k.as_str(),
                    "id" | "href"
                        | "xlink:href"
                        | "x1"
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
            let id = find_attr(&elem.attrs, "id")
                .ok_or_else(|| SvgError::InvalidValue("gradient missing id".to_owned()))?
                .to_owned();
            let href = parse_href_id(&elem.attrs)?;
            let units = match find_attr(&elem.attrs, "gradientUnits") {
                None => None,
                Some("objectBoundingBox") => Some(GradientUnits::ObjectBoundingBox),
                Some("userSpaceOnUse") => Some(GradientUnits::UserSpaceOnUse),
                Some(other) => {
                    return Err(SvgError::InvalidValue(format!(
                        "unknown gradientUnits '{other}'"
                    )));
                }
            };
            let spread = match find_attr(&elem.attrs, "spreadMethod") {
                None => None,
                Some("pad") => Some(SpreadMode::Pad),
                Some("reflect") => Some(SpreadMode::Reflect),
                Some("repeat") => Some(SpreadMode::Repeat),
                Some(other) => {
                    return Err(SvgError::InvalidValue(format!(
                        "unknown spreadMethod '{other}'"
                    )));
                }
            };
            let transform = find_attr(&elem.attrs, "gradientTransform")
                .map(parse_transform)
                .transpose()?;
            let kind = if elem.name == "linearGradient" {
                GradKind::Linear {
                    x1: find_attr(&elem.attrs, "x1").map(parse_grad_coord).transpose()?,
                    y1: find_attr(&elem.attrs, "y1").map(parse_grad_coord).transpose()?,
                    x2: find_attr(&elem.attrs, "x2").map(parse_grad_coord).transpose()?,
                    y2: find_attr(&elem.attrs, "y2").map(parse_grad_coord).transpose()?,
                }
            } else {
                GradKind::Radial {
                    cx: find_attr(&elem.attrs, "cx").map(parse_grad_coord).transpose()?,
                    cy: find_attr(&elem.attrs, "cy").map(parse_grad_coord).transpose()?,
                    r: find_attr(&elem.attrs, "r").map(parse_grad_coord).transpose()?,
                    fx: find_attr(&elem.attrs, "fx").map(parse_grad_coord).transpose()?,
                    fy: find_attr(&elem.attrs, "fy").map(parse_grad_coord).transpose()?,
                }
            };
            let mut stops = Vec::new();
            for child in &elem.children {
                if child.name != "stop" {
                    return Err(SvgError::Unsupported(child.name.clone()));
                }
                for (k, _) in &child.attrs {
                    if !matches!(k.as_str(), "offset" | "stop-color" | "stop-opacity") {
                        return Err(SvgError::Unsupported(format!("attribute:{k}")));
                    }
                }
                let offset = find_attr(&child.attrs, "offset")
                    .map(parse_grad_coord)
                    .transpose()?
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0);
                let mut color = find_attr(&child.attrs, "stop-color")
                    .map(parse_color)
                    .transpose()?
                    .unwrap_or(Color::BLACK);
                if let Some(op) = find_attr(&child.attrs, "stop-opacity") {
                    color.a *= parse_len(op, 1.0)?.clamp(0.0, 1.0);
                }
                stops.push(GradientStop { offset, color });
            }
            ctx.grad_protos.insert(
                id,
                GradProto {
                    href,
                    kind,
                    units,
                    spread,
                    transform,
                    stops,
                },
            );
        }
        "stop" => {
            return Err(SvgError::Syntax("<stop> outside gradient".to_owned()));
        }
        "clipPath" => {
            let units = match find_attr(&elem.attrs, "clipPathUnits") {
                None | Some("userSpaceOnUse") => ClipUnits::UserSpaceOnUse,
                Some("objectBoundingBox") => ClipUnits::ObjectBoundingBox,
                Some(u) => {
                    return Err(SvgError::Unsupported(format!("clipPathUnits:{u}")));
                }
            };
            let base_transform = match units {
                ClipUnits::UserSpaceOnUse => parent_transform,
                ClipUnits::ObjectBoundingBox => Matrix::IDENTITY,
            };
            let mut clip_st = StyleState {
                transform: base_transform,
                ..parent_style.clone()
            };
            apply_style_attrs(
                &mut clip_st,
                &elem.attrs,
                &["clipPathUnits"],
                "clipPath",
                ctx.dash_ref_dim,
            )?;
            let clip_transform = clip_st.transform;
            let id = find_attr(&elem.attrs, "id")
                .ok_or_else(|| SvgError::InvalidValue("<clipPath> missing id".to_owned()))?
                .to_owned();
            for child in &elem.children {
                if !is_shape_elem(&child.name) {
                    return Err(SvgError::Unsupported(child.name.clone()));
                }
                let mut child_st = StyleState {
                    transform: Matrix::IDENTITY,
                    ..clip_st.clone()
                };
                apply_style_attrs(
                    &mut child_st,
                    &child.attrs,
                    shape_allowed_attrs(&child.name),
                    &child.name,
                    ctx.dash_ref_dim,
                )?;
                let (path, _) = shape_path(&child.name, &child.attrs, ctx.canvas_w, ctx.canvas_h)?;
                if !ctx.clip_protos.contains_key(&id) {
                    ctx.clip_protos.insert(
                        id.clone(),
                        ClipProto {
                            id: id.clone(),
                            units,
                            fill_rule: child_st.fill_rule,
                            parent_clip: child_st.clip,
                            clip_transform,
                            child_transform: child_st.transform,
                            path,
                        },
                    );
                }
            }
        }
        name if is_shape_elem(name) => {
            if let Some(id) = find_attr(&elem.attrs, "id") {
                ctx.elem_by_id.insert(id.to_owned(), elem);
            }
        }
        other => return Err(SvgError::Unsupported(other.to_owned())),
    }
    Ok(())
}

struct RenderCtx<'a> {
    canvas_w: f32,
    canvas_h: f32,
    dash_ref_dim: f32,
    grad_protos: &'a HashMap<String, GradProto>,
    clip_protos: &'a HashMap<String, ClipProto>,
    elem_by_id: &'a HashMap<String, &'a XmlElem>,
    emitted_clips: HashMap<String, bool>,
    use_stack: Vec<String>,
    use_expansions: usize,
    seq: usize,
    scene: Scene,
}

impl<'a> RenderCtx<'a> {
    fn resolve_paint(
        &mut self,
        spec: &PaintSpec,
        shape_path_ref: &Path,
        shape_xform: Matrix,
    ) -> Result<Option<PaintRef>, SvgError> {
        match spec {
            PaintSpec::None => Ok(None),
            PaintSpec::Solid(c) => Ok(Some(PaintRef::Solid(*c))),
            PaintSpec::Url(gid) => {
                let resolved = resolve_gradient_proto(gid, self.grad_protos)?;
                let inst_id = format!("{gid}__{}", self.seq);
                let (bx, by, bw, bh) = path_bbox(shape_path_ref);
                let grad_matrix = match resolved.units {
                    GradientUnits::UserSpaceOnUse => shape_xform.multiply(resolved.transform),
                    GradientUnits::ObjectBoundingBox => shape_xform
                        .multiply(Matrix::new(bw, 0.0, 0.0, bh, bx, by))
                        .multiply(resolved.transform),
                };
                let stops = if resolved.stops.is_empty() {
                    vec![GradientStop {
                        offset: 0.0,
                        color: Color::BLACK,
                    }]
                } else {
                    resolved.stops
                };
                let paint = match resolved.kind {
                    ResolvedGradKind::Linear { x1, y1, x2, y2 } => Paint::LinearGradient {
                        x1,
                        y1,
                        x2,
                        y2,
                        spread: resolved.spread,
                        stops,
                        transform: grad_matrix,
                    },
                    ResolvedGradKind::Radial { cx, cy, r, fx, fy } => Paint::RadialGradient {
                        cx,
                        cy,
                        r,
                        fx,
                        fy,
                        spread: resolved.spread,
                        stops,
                        transform: grad_matrix,
                    },
                };
                paint
                    .validate()
                    .map_err(|e| SvgError::InvalidValue(e.to_string()))?;
                self.scene.gradients.push(GradientDef {
                    id: inst_id.clone(),
                    paint,
                });
                Ok(Some(PaintRef::Gradient(inst_id)))
            }
        }
    }

    fn resolve_clip(
        &mut self,
        clip_id: Option<&str>,
        shape_path_ref: &Path,
        shape_xform: Matrix,
        depth: usize,
    ) -> Result<Option<Option<String>>, SvgError> {
        let Some(cid) = clip_id else {
            return Ok(Some(None));
        };
        if depth > MAX_CLIP_DEPTH {
            return Err(SvgError::InvalidValue(format!(
                "clipPath nesting depth limit ({MAX_CLIP_DEPTH}) exceeded"
            )));
        }
        let Some(proto) = self.clip_protos.get(cid).cloned() else {
            // Preserve existing behavior: unknown clip IDs flow through to RenderError::UnknownClip.
            return Ok(Some(Some(cid.to_owned())));
        };
        match proto.units {
            ClipUnits::UserSpaceOnUse => {
                if !self.emitted_clips.contains_key(cid) {
                    let parent_resolved = match proto.parent_clip.as_deref() {
                        None => None,
                        Some(pid) => match self.resolve_clip(
                            Some(pid),
                            shape_path_ref,
                            shape_xform,
                            depth + 1,
                        )? {
                            Some(p) => p,
                            None => return Ok(None),
                        },
                    };
                    self.scene.clips.push(ClipDef {
                        id: proto.id.clone(),
                        fill_rule: proto.fill_rule,
                        parent_clip: parent_resolved,
                        transform: proto.clip_transform.multiply(proto.child_transform),
                        path: proto.path,
                    });
                    self.emitted_clips.insert(cid.to_owned(), true);
                }
                Ok(Some(Some(cid.to_owned())))
            }
            ClipUnits::ObjectBoundingBox => {
                let Some((bx, by, bw, bh)) = raw_path_bbox(shape_path_ref) else {
                    return Ok(None);
                };
                if bw <= 0.0 || bh <= 0.0 {
                    return Ok(None);
                }
                let parent_resolved = match proto.parent_clip.as_deref() {
                    None => None,
                    Some(pid) => match self.resolve_clip(
                        Some(pid),
                        shape_path_ref,
                        shape_xform,
                        depth + 1,
                    )? {
                        Some(p) => p,
                        None => return Ok(None),
                    },
                };
                self.seq += 1;
                let inst_id = format!("{cid}__c{}", self.seq);
                let bbox_matrix = Matrix::new(bw, 0.0, 0.0, bh, bx, by);
                self.scene.clips.push(ClipDef {
                    id: inst_id.clone(),
                    fill_rule: proto.fill_rule,
                    parent_clip: parent_resolved,
                    transform: shape_xform
                        .multiply(proto.clip_transform)
                        .multiply(bbox_matrix)
                        .multiply(proto.child_transform),
                    path: proto.path,
                });
                Ok(Some(Some(inst_id)))
            }
        }
    }

    fn render_elem(&mut self, elem: &XmlElem, parent_style: &StyleState) -> Result<(), SvgError> {
        match elem.name.as_str() {
            "defs" | "linearGradient" | "radialGradient" | "stop" | "clipPath" => Ok(()),
            "g" => {
                let mut st = parent_style.clone();
                apply_style_attrs(&mut st, &elem.attrs, &[], "g", self.dash_ref_dim)?;
                for child in &elem.children {
                    self.render_elem(child, &st)?;
                }
                Ok(())
            }
            "use" => {
                let mut use_style = parent_style.clone();
                apply_style_attrs(
                    &mut use_style,
                    &elem.attrs,
                    &["href", "xlink:href", "x", "y"],
                    "use",
                    self.dash_ref_dim,
                )?;
                let x = find_attr(&elem.attrs, "x")
                    .map(|v| parse_len(v, self.canvas_w))
                    .transpose()?
                    .unwrap_or(0.0);
                let y = find_attr(&elem.attrs, "y")
                    .map(|v| parse_len(v, self.canvas_h))
                    .transpose()?
                    .unwrap_or(0.0);
                use_style.transform = use_style.transform.multiply(Matrix::translate(x, y));

                let target_id = parse_href_id(&elem.attrs)?
                    .ok_or_else(|| SvgError::InvalidValue("<use> missing href".to_owned()))?;
                let own_id = find_attr(&elem.attrs, "id");
                let pushed_own = if let Some(oid) = own_id {
                    if self.use_stack.iter().any(|s| s == oid) {
                        return Err(SvgError::InvalidValue(format!(
                            "cyclic <use> reference involving '{oid}'"
                        )));
                    }
                    self.use_stack.push(oid.to_owned());
                    true
                } else {
                    false
                };

                if self.use_stack.iter().any(|s| s == &target_id) {
                    if pushed_own {
                        self.use_stack.pop();
                    }
                    return Err(SvgError::InvalidValue(format!(
                        "cyclic <use> reference involving '{target_id}'"
                    )));
                }
                if self.use_stack.len() >= MAX_USE_DEPTH {
                    if pushed_own {
                        self.use_stack.pop();
                    }
                    return Err(SvgError::InvalidValue(format!(
                        "<use> recursion depth limit ({MAX_USE_DEPTH}) exceeded"
                    )));
                }

                let target = self
                    .elem_by_id
                    .get(target_id.as_str())
                    .copied()
                    .ok_or_else(|| {
                        SvgError::InvalidValue(format!("unknown <use> target '{target_id}'"))
                    })?;

                if self.use_expansions >= MAX_USE_EXPANSIONS {
                    if pushed_own {
                        self.use_stack.pop();
                    }
                    return Err(SvgError::InvalidValue(format!(
                        "<use> expansion budget ({MAX_USE_EXPANSIONS}) exceeded"
                    )));
                }
                self.use_expansions += 1;
                self.use_stack.push(target_id);
                let res = self.render_elem(target, &use_style);
                self.use_stack.pop();
                if pushed_own {
                    self.use_stack.pop();
                }
                res
            }
            name if is_shape_elem(name) => {
                let mut st = parent_style.clone();
                apply_style_attrs(
                    &mut st,
                    &elem.attrs,
                    shape_allowed_attrs(name),
                    name,
                    self.dash_ref_dim,
                )?;
                let (path, can_fill) =
                    shape_path(name, &elem.attrs, self.canvas_w, self.canvas_h)?;

                let clip_ref = match self.resolve_clip(st.clip.as_deref(), &path, st.transform, 0)? {
                    Some(c) => c,
                    None => return Ok(()),
                };

                if can_fill
                    && let Some(paint_ref) = self.resolve_paint(&st.fill, &path, st.transform)?
                {
                    self.seq += 1;
                    self.scene.commands.push(DrawCmd::Fill {
                        id: format!("s{}", self.seq),
                        paint: paint_ref,
                        fill_rule: st.fill_rule,
                        opacity: (st.opacity * st.fill_opacity).clamp(0.0, 1.0),
                        clip: clip_ref.clone(),
                        transform: st.transform,
                        path: path.clone(),
                    });
                }

                if st.stroke_width > 0.0
                    && let Some(paint_ref) = self.resolve_paint(&st.stroke, &path, st.transform)?
                {
                    let style = StrokeStyle {
                        width: st.stroke_width,
                        cap: st.stroke_cap,
                        join: st.stroke_join,
                        miter_limit: st.miter_limit,
                    };
                    let opacity = (st.opacity * st.stroke_opacity).clamp(0.0, 1.0);
                    if let Some(dash_array) = &st.stroke_dasharray {
                        let pattern = DashPattern {
                            array: dash_array.clone(),
                            offset: st.stroke_dashoffset,
                        };
                        let sx = (st.transform.a * st.transform.a
                            + st.transform.b * st.transform.b)
                            .sqrt();
                        let sy = (st.transform.c * st.transform.c
                            + st.transform.d * st.transform.d)
                            .sqrt();
                        let max_scale = sx.max(sy).max(1e-3);
                        let user_tol = (DEFAULT_FLATTEN_TOLERANCE / max_scale).clamp(1e-4, 0.25);
                        let polys = flatten(&path, Matrix::IDENTITY, user_tol)
                            .map_err(|e| SvgError::InvalidValue(e.to_string()))?;
                        let mut dash_polys = Vec::new();
                        for poly in &polys {
                            let segs = dash_polyline(poly, &pattern)
                                .map_err(|e| SvgError::InvalidValue(e.to_string()))?;
                            dash_polys.extend(segs);
                        }
                        let dash_path = polylines_to_path(&dash_polys);
                        if !dash_path.cmds.is_empty() {
                            self.seq += 1;
                            self.scene.commands.push(DrawCmd::Stroke {
                                id: format!("s{}", self.seq),
                                paint: paint_ref,
                                style,
                                opacity,
                                clip: clip_ref,
                                transform: st.transform,
                                path: dash_path,
                            });
                        }
                    } else {
                        self.seq += 1;
                        self.scene.commands.push(DrawCmd::Stroke {
                            id: format!("s{}", self.seq),
                            paint: paint_ref,
                            style,
                            opacity,
                            clip: clip_ref,
                            transform: st.transform,
                            path,
                        });
                    }
                }
                Ok(())
            }
            other => Err(SvgError::Unsupported(other.to_owned())),
        }
    }
}

/// Parses an SVG 1.1 subset document into a [`Scene`] display list.
pub fn parse_svg(svg: &str) -> Result<Scene, SvgError> {
    let nodes = tokenize_xml(svg)?;
    if nodes.is_empty() {
        return Err(SvgError::Syntax("empty SVG document".to_owned()));
    }
    let root = build_elem_tree(nodes)?;

    let w = find_attr(&root.attrs, "width")
        .map(|v| parse_len(v, 256.0))
        .transpose()?
        .unwrap_or(256.0);
    let h = find_attr(&root.attrs, "height")
        .map(|v| parse_len(v, 256.0))
        .transpose()?
        .unwrap_or(256.0);

    let mut scene = Scene::new(256, 256, Color::TRANSPARENT);
    let mut root_style = StyleState::default();

    if let Some(vb) = find_attr(&root.attrs, "viewBox") {
        let nums = parse_num_list(vb)?;
        if nums.len() != 4 || nums[2] <= 0.0 || nums[3] <= 0.0 {
            return Err(SvgError::InvalidValue("invalid viewBox".to_owned()));
        }
        let out_w = if find_attr(&root.attrs, "width").is_some() {
            w
        } else {
            nums[2]
        };
        let out_h = if find_attr(&root.attrs, "height").is_some() {
            h
        } else {
            nums[3]
        };
        scene.width = out_w.round().max(1.0) as u32;
        scene.height = out_h.round().max(1.0) as u32;
        let sx = out_w / nums[2];
        let sy = out_h / nums[3];
        let s = sx.min(sy);
        let tx = (out_w - nums[2] * s) * 0.5 - nums[0] * s;
        let ty = (out_h - nums[3] * s) * 0.5 - nums[1] * s;
        root_style.transform = Matrix::translate(tx, ty).multiply(Matrix::scale(s, s));
    } else {
        scene.width = w.round().max(1.0) as u32;
        scene.height = h.round().max(1.0) as u32;
    }

    let canvas_w = scene.width as f32;
    let canvas_h = scene.height as f32;
    let dash_ref_dim = ((canvas_w * canvas_w + canvas_h * canvas_h) * 0.5)
        .sqrt()
        .max(1.0);
    apply_style_attrs(&mut root_style, &root.attrs, &[], "svg", dash_ref_dim)?;

    let mut collect = CollectCtx {
        canvas_w,
        canvas_h,
        dash_ref_dim,
        grad_protos: HashMap::new(),
        clip_protos: HashMap::new(),
        elem_by_id: HashMap::new(),
    };
    for child in &root.children {
        collect_defs(child, root_style.transform, &root_style, &mut collect)?;
    }

    // Validate all gradient href chains (catches cycles even if unreferenced).
    for gid in collect.grad_protos.keys() {
        resolve_gradient_proto(gid, &collect.grad_protos)?;
    }

    let mut rctx = RenderCtx {
        canvas_w,
        canvas_h,
        dash_ref_dim,
        grad_protos: &collect.grad_protos,
        clip_protos: &collect.clip_protos,
        elem_by_id: &collect.elem_by_id,
        emitted_clips: HashMap::new(),
        use_stack: Vec::new(),
        use_expansions: 0,
        seq: 0,
        scene,
    };
    for child in &root.children {
        rctx.render_elem(child, &root_style)?;
    }

    Ok(rctx.scene)
}
