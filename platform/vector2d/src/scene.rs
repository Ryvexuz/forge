//! Versioned display list (`schema=1`) serialization and parsing.

use std::collections::HashMap;
use std::fmt;

use crate::geom::Matrix;
use crate::path::{FillRule, Path, PathCmd};
use crate::paint::{Color, GradientStop, Paint, SpreadMode};
use crate::stroke::{LineCap, LineJoin, StrokeStyle};

/// A paint reference in a display list: either inline solid color or named gradient id.
#[derive(Debug, Clone, PartialEq)]
pub enum PaintRef {
    Solid(Color),
    Gradient(String),
}

/// Named gradient entry stored in [`Scene::gradients`].
#[derive(Debug, Clone, PartialEq)]
pub struct GradientDef {
    pub id: String,
    pub paint: Paint,
}

/// Named clip path stored in [`Scene::clips`].
#[derive(Debug, Clone, PartialEq)]
pub struct ClipDef {
    pub id: String,
    pub fill_rule: FillRule,
    pub parent_clip: Option<String>,
    pub transform: Matrix,
    pub path: Path,
}

/// A draw item in a [`Scene`].
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCmd {
    Fill {
        id: String,
        paint: PaintRef,
        fill_rule: FillRule,
        opacity: f32,
        clip: Option<String>,
        transform: Matrix,
        path: Path,
    },
    Stroke {
        id: String,
        paint: PaintRef,
        style: StrokeStyle,
        opacity: f32,
        clip: Option<String>,
        transform: Matrix,
        path: Path,
    },
}

/// Complete vector display list ready for rendering or serialization.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub width: u32,
    pub height: u32,
    pub background: Color,
    pub gradients: Vec<GradientDef>,
    pub clips: Vec<ClipDef>,
    pub commands: Vec<DrawCmd>,
}

impl Scene {
    #[must_use]
    pub fn new(width: u32, height: u32, background: Color) -> Self {
        Self {
            width,
            height,
            background,
            gradients: Vec::new(),
            clips: Vec::new(),
            commands: Vec::new(),
        }
    }
}

/// Errors produced when parsing or validating a display-list scene.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneError {
    EmptyInput,
    MissingSchema,
    UnsupportedSchema(String),
    MissingCanvas,
    WrongFieldCount { line: usize, expected: usize, found: usize },
    InvalidNumber { line: usize, detail: String },
    CarriageReturnInField { line: usize },
    BackslashInName { line: usize, name: String },
    UnknownRecord { line: usize, kind: String },
    UnknownReference { line: usize, name: String },
    InvalidValue { line: usize, detail: String },
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "scene input is empty"),
            Self::MissingSchema => write!(f, "missing schema=1 header"),
            Self::UnsupportedSchema(s) => write!(f, "unsupported scene schema: {s}"),
            Self::MissingCanvas => write!(f, "missing canvas record"),
            Self::WrongFieldCount {
                line,
                expected,
                found,
            } => write!(f, "line {line}: expected {expected} fields, found {found}"),
            Self::InvalidNumber { line, detail } => write!(f, "line {line}: invalid number: {detail}"),
            Self::CarriageReturnInField { line } => {
                write!(f, "line {line}: carriage return inside field")
            }
            Self::BackslashInName { line, name } => {
                write!(f, "line {line}: Windows backslash not allowed in name '{name}'")
            }
            Self::UnknownRecord { line, kind } => write!(f, "line {line}: unknown record '{kind}'"),
            Self::UnknownReference { line, name } => {
                write!(f, "line {line}: unknown reference '{name}'")
            }
            Self::InvalidValue { line, detail } => write!(f, "line {line}: {detail}"),
        }
    }
}

impl std::error::Error for SceneError {}

fn fmt_f32(v: f32) -> String {
    let clean = if v.abs() < 0.00005 { 0.0_f32 } else { v };
    format!("{clean:.4}")
}

fn fmt_matrix(m: Matrix) -> String {
    format!(
        "{},{},{},{},{},{}",
        fmt_f32(m.a),
        fmt_f32(m.b),
        fmt_f32(m.c),
        fmt_f32(m.d),
        fmt_f32(m.e),
        fmt_f32(m.f)
    )
}

fn fmt_fill_rule(r: FillRule) -> &'static str {
    match r {
        FillRule::NonZero => "nonzero",
        FillRule::EvenOdd => "evenodd",
    }
}

fn fmt_spread(s: SpreadMode) -> &'static str {
    match s {
        SpreadMode::Pad => "pad",
        SpreadMode::Reflect => "reflect",
        SpreadMode::Repeat => "repeat",
    }
}

fn fmt_cap(c: LineCap) -> &'static str {
    match c {
        LineCap::Butt => "butt",
        LineCap::Square => "square",
        LineCap::Round => "round",
    }
}

fn fmt_join(j: LineJoin) -> &'static str {
    match j {
        LineJoin::Miter => "miter",
        LineJoin::Bevel => "bevel",
        LineJoin::Round => "round",
    }
}

fn fmt_paint_ref(p: &PaintRef) -> String {
    match p {
        PaintRef::Solid(c) => format!(
            "solid:{}:{}:{}:{}",
            fmt_f32(c.r),
            fmt_f32(c.g),
            fmt_f32(c.b),
            fmt_f32(c.a)
        ),
        PaintRef::Gradient(id) => format!("grad:{id}"),
    }
}

fn fmt_path(path: &Path) -> String {
    let mut parts = Vec::with_capacity(path.cmds.len());
    for cmd in &path.cmds {
        match *cmd {
            PathCmd::MoveTo { x, y } => parts.push(format!("M {} {}", fmt_f32(x), fmt_f32(y))),
            PathCmd::LineTo { x, y } => parts.push(format!("L {} {}", fmt_f32(x), fmt_f32(y))),
            PathCmd::QuadTo { cx, cy, x, y } => parts.push(format!(
                "Q {} {} {} {}",
                fmt_f32(cx),
                fmt_f32(cy),
                fmt_f32(x),
                fmt_f32(y)
            )),
            PathCmd::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => parts.push(format!(
                "C {} {} {} {} {} {}",
                fmt_f32(c1x),
                fmt_f32(c1y),
                fmt_f32(c2x),
                fmt_f32(c2y),
                fmt_f32(x),
                fmt_f32(y)
            )),
            PathCmd::ArcTo {
                rx,
                ry,
                x_axis_rotation_deg,
                large_arc,
                sweep,
                x,
                y,
            } => parts.push(format!(
                "A {} {} {} {} {} {} {}",
                fmt_f32(rx),
                fmt_f32(ry),
                fmt_f32(x_axis_rotation_deg),
                u8::from(large_arc),
                u8::from(sweep),
                fmt_f32(x),
                fmt_f32(y)
            )),
            PathCmd::Close => parts.push("Z".to_owned()),
        }
    }
    parts.join(" ")
}

/// Serializes `scene` into canonical `schema=1` display-list text.
#[must_use]
pub fn write_scene(scene: &Scene) -> String {
    let mut out = String::new();
    out.push_str("schema=1\n");
    out.push_str(&format!(
        "canvas,{},{},{},{},{},{}\n",
        scene.width,
        scene.height,
        fmt_f32(scene.background.r),
        fmt_f32(scene.background.g),
        fmt_f32(scene.background.b),
        fmt_f32(scene.background.a),
    ));

    for grad in &scene.gradients {
        match &grad.paint {
            Paint::Solid(c) => {
                out.push_str(&format!(
                    "grad,{},linear,pad,0.0000,0.0000,1.0000,0.0000,0.0000,0.0000,0.0000,{},{}:{}:{}:{}:{}\n",
                    grad.id,
                    fmt_matrix(Matrix::IDENTITY),
                    fmt_f32(0.0),
                    fmt_f32(c.r),
                    fmt_f32(c.g),
                    fmt_f32(c.b),
                    fmt_f32(c.a)
                ));
            }
            Paint::LinearGradient {
                x1,
                y1,
                x2,
                y2,
                spread,
                stops,
                transform,
            } => {
                let stops_str: Vec<String> = stops
                    .iter()
                    .map(|s| {
                        format!(
                            "{}:{}:{}:{}:{}",
                            fmt_f32(s.offset),
                            fmt_f32(s.color.r),
                            fmt_f32(s.color.g),
                            fmt_f32(s.color.b),
                            fmt_f32(s.color.a)
                        )
                    })
                    .collect();
                out.push_str(&format!(
                    "grad,{},linear,{},{},{},{},{},0.0000,0.0000,0.0000,{},{}\n",
                    grad.id,
                    fmt_spread(*spread),
                    fmt_f32(*x1),
                    fmt_f32(*y1),
                    fmt_f32(*x2),
                    fmt_f32(*y2),
                    fmt_matrix(*transform),
                    stops_str.join(";")
                ));
            }
            Paint::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                spread,
                stops,
                transform,
            } => {
                let stops_str: Vec<String> = stops
                    .iter()
                    .map(|s| {
                        format!(
                            "{}:{}:{}:{}:{}",
                            fmt_f32(s.offset),
                            fmt_f32(s.color.r),
                            fmt_f32(s.color.g),
                            fmt_f32(s.color.b),
                            fmt_f32(s.color.a)
                        )
                    })
                    .collect();
                out.push_str(&format!(
                    "grad,{},radial,{},{},{},0.0000,0.0000,{},{},{},{},{}\n",
                    grad.id,
                    fmt_spread(*spread),
                    fmt_f32(*cx),
                    fmt_f32(*cy),
                    fmt_f32(*r),
                    fmt_f32(*fx),
                    fmt_f32(*fy),
                    fmt_matrix(*transform),
                    stops_str.join(";")
                ));
            }
        }
    }

    for clip in &scene.clips {
        let parent = clip.parent_clip.as_deref().unwrap_or("none");
        out.push_str(&format!(
            "clip,{},{},{},{},{}\n",
            clip.id,
            fmt_fill_rule(clip.fill_rule),
            parent,
            fmt_matrix(clip.transform),
            fmt_path(&clip.path)
        ));
    }

    for cmd in &scene.commands {
        match cmd {
            DrawCmd::Fill {
                id,
                paint,
                fill_rule,
                opacity,
                clip,
                transform,
                path,
            } => {
                let clip_str = clip.as_deref().unwrap_or("none");
                out.push_str(&format!(
                    "fill,{},{},{},{},{},{},{}\n",
                    id,
                    fmt_paint_ref(paint),
                    fmt_fill_rule(*fill_rule),
                    fmt_f32(*opacity),
                    clip_str,
                    fmt_matrix(*transform),
                    fmt_path(path)
                ));
            }
            DrawCmd::Stroke {
                id,
                paint,
                style,
                opacity,
                clip,
                transform,
                path,
            } => {
                let clip_str = clip.as_deref().unwrap_or("none");
                out.push_str(&format!(
                    "stroke,{},{},{},{},{},{},{},{},{},{}\n",
                    id,
                    fmt_paint_ref(paint),
                    fmt_f32(style.width),
                    fmt_cap(style.cap),
                    fmt_join(style.join),
                    fmt_f32(style.miter_limit),
                    fmt_f32(*opacity),
                    clip_str,
                    fmt_matrix(*transform),
                    fmt_path(path)
                ));
            }
        }
    }

    out
}

fn check_name(line: usize, s: &str) -> Result<String, SceneError> {
    if s.contains('\r') {
        return Err(SceneError::CarriageReturnInField { line });
    }
    if s.contains('\\') {
        return Err(SceneError::BackslashInName {
            line,
            name: s.to_owned(),
        });
    }
    if s.is_empty() {
        return Err(SceneError::InvalidValue {
            line,
            detail: "empty identifier".to_owned(),
        });
    }
    Ok(s.to_owned())
}

fn parse_f32(line: usize, s: &str) -> Result<f32, SceneError> {
    if s.contains('\r') {
        return Err(SceneError::CarriageReturnInField { line });
    }
    let v: f32 = s.parse().map_err(|_| SceneError::InvalidNumber {
        line,
        detail: s.to_owned(),
    })?;
    if !v.is_finite() {
        return Err(SceneError::InvalidNumber {
            line,
            detail: format!("non-finite value '{s}'"),
        });
    }
    Ok(v)
}

fn parse_u32(line: usize, s: &str) -> Result<u32, SceneError> {
    if s.contains('\r') {
        return Err(SceneError::CarriageReturnInField { line });
    }
    s.parse::<u32>().map_err(|_| SceneError::InvalidNumber {
        line,
        detail: s.to_owned(),
    })
}

fn parse_matrix(line: usize, fields: &[&str]) -> Result<Matrix, SceneError> {
    if fields.len() != 6 {
        return Err(SceneError::InvalidValue {
            line,
            detail: "matrix requires 6 components".to_owned(),
        });
    }
    Ok(Matrix::new(
        parse_f32(line, fields[0])?,
        parse_f32(line, fields[1])?,
        parse_f32(line, fields[2])?,
        parse_f32(line, fields[3])?,
        parse_f32(line, fields[4])?,
        parse_f32(line, fields[5])?,
    ))
}

fn parse_fill_rule(line: usize, s: &str) -> Result<FillRule, SceneError> {
    match s {
        "nonzero" => Ok(FillRule::NonZero),
        "evenodd" => Ok(FillRule::EvenOdd),
        other => Err(SceneError::InvalidValue {
            line,
            detail: format!("unknown fill rule '{other}'"),
        }),
    }
}

fn parse_spread(line: usize, s: &str) -> Result<SpreadMode, SceneError> {
    match s {
        "pad" => Ok(SpreadMode::Pad),
        "reflect" => Ok(SpreadMode::Reflect),
        "repeat" => Ok(SpreadMode::Repeat),
        other => Err(SceneError::InvalidValue {
            line,
            detail: format!("unknown spread mode '{other}'"),
        }),
    }
}

fn parse_cap(line: usize, s: &str) -> Result<LineCap, SceneError> {
    match s {
        "butt" => Ok(LineCap::Butt),
        "square" => Ok(LineCap::Square),
        "round" => Ok(LineCap::Round),
        other => Err(SceneError::InvalidValue {
            line,
            detail: format!("unknown line cap '{other}'"),
        }),
    }
}

fn parse_join(line: usize, s: &str) -> Result<LineJoin, SceneError> {
    match s {
        "miter" => Ok(LineJoin::Miter),
        "bevel" => Ok(LineJoin::Bevel),
        "round" => Ok(LineJoin::Round),
        other => Err(SceneError::InvalidValue {
            line,
            detail: format!("unknown line join '{other}'"),
        }),
    }
}

fn parse_paint_ref(
    line: usize,
    s: &str,
    grad_ids: &HashMap<String, usize>,
) -> Result<PaintRef, SceneError> {
    if let Some(rest) = s.strip_prefix("solid:") {
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() != 4 {
            return Err(SceneError::InvalidValue {
                line,
                detail: format!("solid paint expects 4 channels: '{s}'"),
            });
        }
        return Ok(PaintRef::Solid(Color::new(
            parse_f32(line, parts[0])?,
            parse_f32(line, parts[1])?,
            parse_f32(line, parts[2])?,
            parse_f32(line, parts[3])?,
        )));
    }
    if let Some(id) = s.strip_prefix("grad:") {
        let id = check_name(line, id)?;
        if !grad_ids.contains_key(&id) {
            return Err(SceneError::UnknownReference { line, name: id });
        }
        return Ok(PaintRef::Gradient(id));
    }
    Err(SceneError::InvalidValue {
        line,
        detail: format!("invalid paint reference '{s}'"),
    })
}

fn parse_path_cmds(line: usize, s: &str) -> Result<Path, SceneError> {
    if s.contains('\r') {
        return Err(SceneError::CarriageReturnInField { line });
    }
    let tokens: Vec<&str> = s.split_whitespace().collect();
    let mut path = Path::new();
    let mut i = 0_usize;
    while i < tokens.len() {
        match tokens[i] {
            "M" => {
                if i + 2 >= tokens.len() {
                    return Err(SceneError::InvalidValue {
                        line,
                        detail: "incomplete M command".to_owned(),
                    });
                }
                path.move_to(parse_f32(line, tokens[i + 1])?, parse_f32(line, tokens[i + 2])?);
                i += 3;
            }
            "L" => {
                if i + 2 >= tokens.len() {
                    return Err(SceneError::InvalidValue {
                        line,
                        detail: "incomplete L command".to_owned(),
                    });
                }
                path.line_to(parse_f32(line, tokens[i + 1])?, parse_f32(line, tokens[i + 2])?);
                i += 3;
            }
            "Q" => {
                if i + 4 >= tokens.len() {
                    return Err(SceneError::InvalidValue {
                        line,
                        detail: "incomplete Q command".to_owned(),
                    });
                }
                path.quad_to(
                    parse_f32(line, tokens[i + 1])?,
                    parse_f32(line, tokens[i + 2])?,
                    parse_f32(line, tokens[i + 3])?,
                    parse_f32(line, tokens[i + 4])?,
                );
                i += 5;
            }
            "C" => {
                if i + 6 >= tokens.len() {
                    return Err(SceneError::InvalidValue {
                        line,
                        detail: "incomplete C command".to_owned(),
                    });
                }
                path.cubic_to(
                    parse_f32(line, tokens[i + 1])?,
                    parse_f32(line, tokens[i + 2])?,
                    parse_f32(line, tokens[i + 3])?,
                    parse_f32(line, tokens[i + 4])?,
                    parse_f32(line, tokens[i + 5])?,
                    parse_f32(line, tokens[i + 6])?,
                );
                i += 7;
            }
            "A" => {
                if i + 7 >= tokens.len() {
                    return Err(SceneError::InvalidValue {
                        line,
                        detail: "incomplete A command".to_owned(),
                    });
                }
                let large = match tokens[i + 4] {
                    "0" => false,
                    "1" => true,
                    other => {
                        return Err(SceneError::InvalidValue {
                            line,
                            detail: format!("invalid arc large flag '{other}'"),
                        });
                    }
                };
                let sweep = match tokens[i + 5] {
                    "0" => false,
                    "1" => true,
                    other => {
                        return Err(SceneError::InvalidValue {
                            line,
                            detail: format!("invalid arc sweep flag '{other}'"),
                        });
                    }
                };
                path.arc_to(
                    parse_f32(line, tokens[i + 1])?,
                    parse_f32(line, tokens[i + 2])?,
                    parse_f32(line, tokens[i + 3])?,
                    large,
                    sweep,
                    parse_f32(line, tokens[i + 6])?,
                    parse_f32(line, tokens[i + 7])?,
                );
                i += 8;
            }
            "Z" => {
                path.close();
                i += 1;
            }
            other => {
                return Err(SceneError::InvalidValue {
                    line,
                    detail: format!("unknown path command '{other}'"),
                });
            }
        }
    }
    path.validate().map_err(|e| SceneError::InvalidValue {
        line,
        detail: e.to_string(),
    })?;
    Ok(path)
}

/// Parses a `schema=1` display list into a validated [`Scene`].
pub fn parse_scene(input: &str) -> Result<Scene, SceneError> {
    if input.trim().is_empty() {
        return Err(SceneError::EmptyInput);
    }

    let mut lines_iter = input.split('\n').enumerate().peekable();
    let mut saw_schema = false;
    let mut canvas: Option<(u32, u32, Color)> = None;
    let mut gradients = Vec::new();
    let mut grad_ids: HashMap<String, usize> = HashMap::new();
    let mut clips = Vec::new();
    let mut clip_ids: HashMap<String, usize> = HashMap::new();
    let mut commands = Vec::new();

    for (idx, raw_line) in &mut lines_iter {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.contains('\r') {
            return Err(SceneError::CarriageReturnInField { line: line_no });
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !saw_schema {
            if let Some(ver) = line.strip_prefix("schema=") {
                if ver != "1" {
                    return Err(SceneError::UnsupportedSchema(ver.to_owned()));
                }
                saw_schema = true;
                continue;
            }
            return Err(SceneError::MissingSchema);
        }

        let fields: Vec<&str> = line.split(',').collect();
        for f in &fields {
            if f.contains('\r') {
                return Err(SceneError::CarriageReturnInField { line: line_no });
            }
        }

        match fields[0] {
            "canvas" => {
                if fields.len() != 7 {
                    return Err(SceneError::WrongFieldCount {
                        line: line_no,
                        expected: 7,
                        found: fields.len(),
                    });
                }
                let w = parse_u32(line_no, fields[1])?;
                let h = parse_u32(line_no, fields[2])?;
                let bg = Color::new(
                    parse_f32(line_no, fields[3])?,
                    parse_f32(line_no, fields[4])?,
                    parse_f32(line_no, fields[5])?,
                    parse_f32(line_no, fields[6])?,
                );
                canvas = Some((w, h, bg));
            }
            "grad" => {
                if fields.len() != 18 {
                    return Err(SceneError::WrongFieldCount {
                        line: line_no,
                        expected: 18,
                        found: fields.len(),
                    });
                }
                let id = check_name(line_no, fields[1])?;
                let kind = fields[2];
                let spread = parse_spread(line_no, fields[3])?;
                let x1 = parse_f32(line_no, fields[4])?;
                let y1 = parse_f32(line_no, fields[5])?;
                let x2 = parse_f32(line_no, fields[6])?;
                let y2 = parse_f32(line_no, fields[7])?;
                let r = parse_f32(line_no, fields[8])?;
                let fx = parse_f32(line_no, fields[9])?;
                let fy = parse_f32(line_no, fields[10])?;
                let matrix = parse_matrix(line_no, &fields[11..17])?;

                let mut stops = Vec::new();
                for stop_str in fields[17].split(';') {
                    let parts: Vec<&str> = stop_str.split(':').collect();
                    if parts.len() != 5 {
                        return Err(SceneError::InvalidValue {
                            line: line_no,
                            detail: format!("invalid gradient stop '{stop_str}'"),
                        });
                    }
                    stops.push(GradientStop {
                        offset: parse_f32(line_no, parts[0])?,
                        color: Color::new(
                            parse_f32(line_no, parts[1])?,
                            parse_f32(line_no, parts[2])?,
                            parse_f32(line_no, parts[3])?,
                            parse_f32(line_no, parts[4])?,
                        ),
                    });
                }

                let paint = match kind {
                    "linear" => Paint::LinearGradient {
                        x1,
                        y1,
                        x2,
                        y2,
                        spread,
                        stops,
                        transform: matrix,
                    },
                    "radial" => Paint::RadialGradient {
                        cx: x1,
                        cy: y1,
                        r,
                        fx,
                        fy,
                        spread,
                        stops,
                        transform: matrix,
                    },
                    other => {
                        return Err(SceneError::InvalidValue {
                            line: line_no,
                            detail: format!("unknown gradient kind '{other}'"),
                        });
                    }
                };
                paint.validate().map_err(|e| SceneError::InvalidValue {
                    line: line_no,
                    detail: e.to_string(),
                })?;

                grad_ids.insert(id.clone(), gradients.len());
                gradients.push(GradientDef { id, paint });
            }
            "clip" => {
                if fields.len() != 11 {
                    return Err(SceneError::WrongFieldCount {
                        line: line_no,
                        expected: 11,
                        found: fields.len(),
                    });
                }
                let id = check_name(line_no, fields[1])?;
                let fill_rule = parse_fill_rule(line_no, fields[2])?;
                let parent_clip = if fields[3] == "none" {
                    None
                } else {
                    let pid = check_name(line_no, fields[3])?;
                    if !clip_ids.contains_key(&pid) {
                        return Err(SceneError::UnknownReference {
                            line: line_no,
                            name: pid,
                        });
                    }
                    Some(pid)
                };
                let transform = parse_matrix(line_no, &fields[4..10])?;
                let path = parse_path_cmds(line_no, fields[10])?;
                clip_ids.insert(id.clone(), clips.len());
                clips.push(ClipDef {
                    id,
                    fill_rule,
                    parent_clip,
                    transform,
                    path,
                });
            }
            "fill" => {
                if fields.len() != 13 {
                    return Err(SceneError::WrongFieldCount {
                        line: line_no,
                        expected: 13,
                        found: fields.len(),
                    });
                }
                let id = check_name(line_no, fields[1])?;
                let paint = parse_paint_ref(line_no, fields[2], &grad_ids)?;
                let fill_rule = parse_fill_rule(line_no, fields[3])?;
                let opacity = parse_f32(line_no, fields[4])?;
                if !(0.0..=1.0).contains(&opacity) {
                    return Err(SceneError::InvalidValue {
                        line: line_no,
                        detail: "opacity must be in [0.0, 1.0]".to_owned(),
                    });
                }
                let clip = if fields[5] == "none" {
                    None
                } else {
                    let cid = check_name(line_no, fields[5])?;
                    if !clip_ids.contains_key(&cid) {
                        return Err(SceneError::UnknownReference {
                            line: line_no,
                            name: cid,
                        });
                    }
                    Some(cid)
                };
                let transform = parse_matrix(line_no, &fields[6..12])?;
                let path = parse_path_cmds(line_no, fields[12])?;
                commands.push(DrawCmd::Fill {
                    id,
                    paint,
                    fill_rule,
                    opacity,
                    clip,
                    transform,
                    path,
                });
            }
            "stroke" => {
                if fields.len() != 16 {
                    return Err(SceneError::WrongFieldCount {
                        line: line_no,
                        expected: 16,
                        found: fields.len(),
                    });
                }
                let id = check_name(line_no, fields[1])?;
                let paint = parse_paint_ref(line_no, fields[2], &grad_ids)?;
                let width = parse_f32(line_no, fields[3])?;
                if width <= 0.0 {
                    return Err(SceneError::InvalidValue {
                        line: line_no,
                        detail: "stroke width must be > 0".to_owned(),
                    });
                }
                let cap = parse_cap(line_no, fields[4])?;
                let join = parse_join(line_no, fields[5])?;
                let miter_limit = parse_f32(line_no, fields[6])?;
                if miter_limit < 0.0 {
                    return Err(SceneError::InvalidValue {
                        line: line_no,
                        detail: "miter_limit must be >= 0".to_owned(),
                    });
                }
                let opacity = parse_f32(line_no, fields[7])?;
                if !(0.0..=1.0).contains(&opacity) {
                    return Err(SceneError::InvalidValue {
                        line: line_no,
                        detail: "opacity must be in [0.0, 1.0]".to_owned(),
                    });
                }
                let clip = if fields[8] == "none" {
                    None
                } else {
                    let cid = check_name(line_no, fields[8])?;
                    if !clip_ids.contains_key(&cid) {
                        return Err(SceneError::UnknownReference {
                            line: line_no,
                            name: cid,
                        });
                    }
                    Some(cid)
                };
                let transform = parse_matrix(line_no, &fields[9..15])?;
                let path = parse_path_cmds(line_no, fields[15])?;
                commands.push(DrawCmd::Stroke {
                    id,
                    paint,
                    style: StrokeStyle {
                        width,
                        cap,
                        join,
                        miter_limit,
                    },
                    opacity,
                    clip,
                    transform,
                    path,
                });
            }
            other => {
                return Err(SceneError::UnknownRecord {
                    line: line_no,
                    kind: other.to_owned(),
                });
            }
        }
    }

    if !saw_schema {
        return Err(SceneError::MissingSchema);
    }
    let (width, height, background) = canvas.ok_or(SceneError::MissingCanvas)?;

    Ok(Scene {
        width,
        height,
        background,
        gradients,
        clips,
        commands,
    })
}
