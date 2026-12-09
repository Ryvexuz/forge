use std::collections::BTreeMap;
use std::f64::consts::PI;

use crate::brep::{
    CurveGeom, Edge, EdgeId, EdgeLoop, Face, FaceId, OrientedEdge, SemanticTag, Solid,
    SurfaceGeom, TopoRole, Vertex, VertexId, allocate_solid_id,
};
use crate::config::{BrepConfig, parse_strict_f64};
use crate::error::CadError;
use crate::math::{
    Vec3, check_vec3_bounded, cross3, default_ortho_ref, dist3, dot3, normalize3,
    orthonormal_frame, scale3, sub3,
};
use crate::nurbs::{NurbsCurve, NurbsSurface};

#[derive(Debug, Clone, PartialEq)]
pub struct StepImportReport {
    pub schema: String,
    pub unit_name: String,
    pub unit_scale_to_mm: f64,
    pub root_count: usize,
    pub solid: Solid,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StepSurfaceReport {
    pub schema: String,
    pub unit_name: String,
    pub unit_scale_to_mm: f64,
    pub surface: NurbsSurface,
}

const APPROVED_ENTITIES: &[&str] = &[
    // Product / Header / Context
    "SHAPE_DEFINITION_REPRESENTATION",
    "PRODUCT_DEFINITION_SHAPE",
    "PRODUCT_DEFINITION",
    "PRODUCT_DEFINITION_FORMATION",
    "PRODUCT_DEFINITION_CONTEXT",
    "PRODUCT_CONTEXT",
    "PRODUCT",
    "PRODUCT_CATEGORY",
    "PRODUCT_RELATED_PRODUCT_CATEGORY",
    "APPLICATION_CONTEXT",
    "APPLICATION_PROTOCOL_DEFINITION",
    "ADVANCED_BREP_SHAPE_REPRESENTATION",
    "SHAPE_REPRESENTATION",
    "GEOMETRIC_REPRESENTATION_CONTEXT",
    "GLOBAL_UNIT_ASSIGNED_CONTEXT",
    "GLOBAL_UNCERTAINTY_ASSIGNED_CONTEXT",
    "REPRESENTATION_CONTEXT",
    "UNCERTAINTY_MEASURE_WITH_UNIT",
    "SI_UNIT",
    "NAMED_UNIT",
    "LENGTH_UNIT",
    "PLANE_ANGLE_UNIT",
    "SOLID_ANGLE_UNIT",
    // Topology
    "MANIFOLD_SOLID_BREP",
    "CLOSED_SHELL",
    "OPEN_SHELL",
    "ADVANCED_FACE",
    "FACE_SURFACE",
    "FACE_OUTER_BOUND",
    "FACE_BOUND",
    "EDGE_LOOP",
    "ORIENTED_EDGE",
    "EDGE_CURVE",
    "VERTEX_POINT",
    // Geometry
    "CARTESIAN_POINT",
    "DIRECTION",
    "VECTOR",
    "AXIS2_PLACEMENT_3D",
    "PLANE",
    "CYLINDRICAL_SURFACE",
    "LINE",
    "CIRCLE",
    "B_SPLINE_SURFACE_WITH_KNOTS",
    "RATIONAL_B_SPLINE_SURFACE",
    "B_SPLINE_SURFACE",
    "BOUNDED_SURFACE",
    "SURFACE",
    "B_SPLINE_CURVE_WITH_KNOTS",
    "RATIONAL_B_SPLINE_CURVE",
    "B_SPLINE_CURVE",
    "BOUNDED_CURVE",
    "CURVE",
    "GEOMETRIC_REPRESENTATION_ITEM",
    "REPRESENTATION_ITEM",
];

// =========================================================================
// Lexer & AST
// =========================================================================

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Str(String),
    Enum(String),
    Ref(u64),
    Int(i64),
    Float(f64),
    LParen,
    RParen,
    Comma,
    Semi,
    Equals,
    Dollar,
    Star,
}

#[derive(Debug, Clone)]
enum StepArg {
    Ref(u64),
    Str(String),
    Enum(String),
    Int(i64),
    Float(f64),
    List(Vec<StepArg>),
    TypedValue(String, Box<StepArg>),
    Unset,
    Star,
}

#[derive(Debug, Clone)]
struct EntityPart {
    name: String,
    args: Vec<StepArg>,
}

#[derive(Debug, Clone)]
struct DataEntity {
    parts: Vec<EntityPart>,
}

impl DataEntity {
    fn find_part(&self, name: &str) -> Option<&EntityPart> {
        self.parts.iter().find(|p| p.name == name)
    }

    fn has_part(&self, name: &str) -> bool {
        self.parts.iter().any(|p| p.name == name)
    }
}

fn tokenize_step(input: &str) -> Result<Vec<Token>, CadError> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Comments /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut closed = false;
            while i + 1 < len {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(CadError::invalid_input(
                    "step.lexer",
                    "unclosed `/* ... */` comment",
                ));
            }
            continue;
        }
        match b {
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b';' => {
                tokens.push(Token::Semi);
                i += 1;
            }
            b'=' => {
                tokens.push(Token::Equals);
                i += 1;
            }
            b'$' => {
                tokens.push(Token::Dollar);
                i += 1;
            }
            b'*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            b'\'' => {
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < len {
                    let ch_b = bytes[i];
                    if ch_b < 0x20 || ch_b == 0x7F {
                        return Err(CadError::invalid_input(
                            "step.lexer",
                            "control character inside STEP string literal",
                        ));
                    }
                    if ch_b == b'\'' {
                        if i + 1 < len && bytes[i + 1] == b'\'' {
                            s.push('\'');
                            i += 2;
                            continue;
                        } else {
                            i += 1;
                            closed = true;
                            break;
                        }
                    }
                    let ch = input[i..].chars().next().ok_or_else(|| {
                        CadError::invalid_input("step.lexer", "invalid UTF-8 in STEP string")
                    })?;
                    s.push(ch);
                    i += ch.len_utf8();
                }
                if !closed {
                    return Err(CadError::invalid_input(
                        "step.lexer",
                        "unclosed string literal",
                    ));
                }
                tokens.push(Token::Str(s));
            }
            b'.' => {
                i += 1;
                let start = i;
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if i >= len || bytes[i] != b'.' || i == start {
                    return Err(CadError::invalid_input(
                        "step.lexer",
                        "malformed enumeration literal",
                    ));
                }
                let enum_name = input[start..i].to_ascii_uppercase();
                i += 1;
                tokens.push(Token::Enum(enum_name));
            }
            b'#' => {
                i += 1;
                let start = i;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i == start {
                    return Err(CadError::invalid_input(
                        "step.lexer",
                        "empty `#` entity reference",
                    ));
                }
                let id_str = &input[start..i];
                let id: u64 = id_str.parse().map_err(|_| {
                    CadError::invalid_input("step.lexer", format!("invalid entity id `#{id_str}`"))
                })?;
                if id == 0 {
                    return Err(CadError::invalid_input(
                        "step.lexer",
                        "entity id `#0` is forbidden",
                    ));
                }
                tokens.push(Token::Ref(id));
            }
            b'+' | b'-' | b'0'..=b'9' => {
                let start = i;
                if bytes[i] == b'+' || bytes[i] == b'-' {
                    i += 1;
                }
                let mut has_dot = false;
                let mut has_exp = false;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i < len && bytes[i] == b'.' {
                    has_dot = true;
                    i += 1;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
                    has_exp = true;
                    i += 1;
                    if i < len && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    let exp_start = i;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == exp_start {
                        return Err(CadError::invalid_input(
                            "step.lexer",
                            "malformed exponent in STEP numeric literal",
                        ));
                    }
                }
                let num_str = &input[start..i];
                if has_dot || has_exp {
                    let v = parse_strict_f64(num_str, "step.float")?;
                    tokens.push(Token::Float(v));
                } else {
                    let v: i64 = num_str.parse().map_err(|_| {
                        CadError::invalid_input(
                            "step.lexer",
                            format!("invalid integer `{num_str}`"),
                        )
                    })?;
                    tokens.push(Token::Int(v));
                }
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                let start = i;
                while i < len
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
                {
                    i += 1;
                }
                let ident = input[start..i].to_ascii_uppercase();
                tokens.push(Token::Ident(ident));
            }
            _ => {
                return Err(CadError::invalid_input(
                    "step.lexer",
                    format!("unexpected character `{}` in STEP input", b as char),
                ));
            }
        }
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Result<Token, CadError> {
        if self.pos >= self.tokens.len() {
            return Err(CadError::incomplete_artifact("unexpected end of STEP tokens"));
        }
        let tok = self.tokens[self.pos].clone();
        self.pos += 1;
        Ok(tok)
    }

    fn expect_ident(&mut self, expected: &str) -> Result<(), CadError> {
        match self.next()? {
            Token::Ident(s) if s == expected => Ok(()),
            other => Err(CadError::unsupported_format(format!(
                "expected `{expected}`, got `{other:?}`"
            ))),
        }
    }

    fn expect_token(&mut self, expected: Token) -> Result<(), CadError> {
        let tok = self.next()?;
        if tok == expected {
            Ok(())
        } else {
            Err(CadError::invalid_input(
                "step.parser",
                format!("expected `{expected:?}`, got `{tok:?}`"),
            ))
        }
    }

    fn parse_arg(&mut self) -> Result<StepArg, CadError> {
        self.parse_arg_depth(0)
    }

    fn parse_arg_depth(&mut self, depth: usize) -> Result<StepArg, CadError> {
        const MAX_ARG_DEPTH: usize = 64;
        if depth >= MAX_ARG_DEPTH {
            return Err(CadError::invalid_input(
                "step.parser",
                format!("STEP argument nesting depth exceeds limit ({MAX_ARG_DEPTH})"),
            ));
        }
        match self.next()? {
            Token::Ref(id) => Ok(StepArg::Ref(id)),
            Token::Str(s) => Ok(StepArg::Str(s)),
            Token::Enum(e) => Ok(StepArg::Enum(e)),
            Token::Int(i) => Ok(StepArg::Int(i)),
            Token::Float(f) => Ok(StepArg::Float(f)),
            Token::Dollar => Ok(StepArg::Unset),
            Token::Star => Ok(StepArg::Star),
            Token::LParen => {
                let mut items = Vec::new();
                if self.peek() == Some(&Token::RParen) {
                    self.next()?;
                    return Ok(StepArg::List(items));
                }
                loop {
                    items.push(self.parse_arg_depth(depth + 1)?);
                    match self.next()? {
                        Token::Comma => continue,
                        Token::RParen => break,
                        other => {
                            return Err(CadError::invalid_input(
                                "step.parser",
                                format!("expected `,` or `)` in list, got `{other:?}`"),
                            ));
                        }
                    }
                }
                Ok(StepArg::List(items))
            }
            Token::Ident(name) => {
                if name.is_empty() {
                    return Err(CadError::invalid_input(
                        "step.parser",
                        "empty typed value identifier",
                    ));
                }
                self.expect_token(Token::LParen)?;
                let inner = self.parse_arg_depth(depth + 1)?;
                self.expect_token(Token::RParen)?;
                Ok(StepArg::TypedValue(name, Box::new(inner)))
            }
            other => Err(CadError::invalid_input(
                "step.parser",
                format!("unexpected token `{other:?}` in argument"),
            )),
        }
    }

    fn parse_arg_list(&mut self) -> Result<Vec<StepArg>, CadError> {
        self.expect_token(Token::LParen)?;
        let mut args = Vec::new();
        if self.peek() == Some(&Token::RParen) {
            self.next()?;
            return Ok(args);
        }
        loop {
            args.push(self.parse_arg()?);
            match self.next()? {
                Token::Comma => continue,
                Token::RParen => break,
                other => {
                    return Err(CadError::invalid_input(
                        "step.parser",
                        format!("expected `,` or `)` in entity arguments, got `{other:?}`"),
                    ));
                }
            }
        }
        Ok(args)
    }

    fn parse_entity_part(&mut self) -> Result<EntityPart, CadError> {
        let name = match self.next()? {
            Token::Ident(s) => s,
            other => {
                return Err(CadError::invalid_input(
                    "step.parser",
                    format!("expected entity name, got `{other:?}`"),
                ));
            }
        };
        let args = self.parse_arg_list()?;
        Ok(EntityPart { name, args })
    }
}

struct ParsedStepFile {
    schema: String,
    entities: BTreeMap<u64, DataEntity>,
}

fn parse_step_document(step_text: &str, config: &BrepConfig) -> Result<ParsedStepFile, CadError> {
    if step_text.is_empty() {
        return Err(CadError::incomplete_artifact("empty STEP input"));
    }
    if step_text.len() > config.max_input_bytes {
        return Err(CadError::resource_limit(format!(
            "STEP input {} bytes exceeds max_input_bytes={}",
            step_text.len(),
            config.max_input_bytes
        )));
    }

    let tokens = tokenize_step(step_text)?;
    let mut p = Parser { tokens, pos: 0 };

    p.expect_ident("ISO-10303-21")?;
    p.expect_token(Token::Semi)?;
    p.expect_ident("HEADER")?;
    p.expect_token(Token::Semi)?;

    let mut schema: Option<String> = None;
    loop {
        match p.peek() {
            Some(Token::Ident(s)) if s == "ENDSEC" => {
                p.next()?;
                p.expect_token(Token::Semi)?;
                break;
            }
            Some(Token::Ident(_)) => {
                let part = p.parse_entity_part()?;
                p.expect_token(Token::Semi)?;
                if part.name == "FILE_SCHEMA" {
                    let schemas = match part.args.first() {
                        Some(StepArg::List(list)) => list,
                        _ => {
                            return Err(CadError::unsupported_format(
                                "malformed FILE_SCHEMA header",
                            ));
                        }
                    };
                    let mut approved_found = None;
                    for item in schemas {
                        if let StepArg::Str(s) = item {
                            let upper = s.trim().to_ascii_uppercase();
                            let prefix = upper.split_whitespace().next().unwrap_or("");
                            if prefix == config.approved_schema {
                                approved_found = Some(s.clone());
                            }
                        }
                    }
                    let Some(found) = approved_found else {
                        return Err(CadError::unsupported_format(format!(
                            "FILE_SCHEMA does not contain approved schema `{}`",
                            config.approved_schema
                        )));
                    };
                    schema = Some(found);
                }
            }
            other => {
                return Err(CadError::invalid_input(
                    "step.header",
                    format!("unexpected token `{other:?}` in HEADER section"),
                ));
            }
        }
    }

    let schema = schema.ok_or_else(|| {
        CadError::unsupported_format("missing FILE_SCHEMA in STEP HEADER")
    })?;

    p.expect_ident("DATA")?;
    p.expect_token(Token::Semi)?;

    let mut entities = BTreeMap::new();
    loop {
        match p.peek() {
            Some(Token::Ident(s)) if s == "ENDSEC" => {
                p.next()?;
                p.expect_token(Token::Semi)?;
                break;
            }
            Some(Token::Ref(id)) => {
                let id = *id;
                p.next()?;
                p.expect_token(Token::Equals)?;
                let parts = if p.peek() == Some(&Token::LParen) {
                    p.next()?;
                    let mut list = Vec::new();
                    while p.peek() != Some(&Token::RParen) {
                        list.push(p.parse_entity_part()?);
                    }
                    p.next()?;
                    if list.is_empty() {
                        return Err(CadError::invalid_input(
                            "step.data",
                            format!("empty complex entity `#{id}`"),
                        ));
                    }
                    list
                } else {
                    vec![p.parse_entity_part()?]
                };
                p.expect_token(Token::Semi)?;

                for part in &parts {
                    if !APPROVED_ENTITIES.contains(&part.name.as_str()) {
                        return Err(CadError::unsupported_format(format!(
                            "unsupported STEP entity `{}` in `#{id}`",
                            part.name
                        )));
                    }
                }

                if entities.insert(id, DataEntity { parts }).is_some() {
                    return Err(CadError::invalid_input(
                        "step.data",
                        format!("duplicate entity id `#{id}`"),
                    ));
                }
                if entities.len() > config.max_entities {
                    return Err(CadError::resource_limit(format!(
                        "STEP entity count exceeds max_entities={}",
                        config.max_entities
                    )));
                }
            }
            other => {
                return Err(CadError::invalid_input(
                    "step.data",
                    format!("unexpected token `{other:?}` in DATA section"),
                ));
            }
        }
    }

    p.expect_ident("END-ISO-10303-21")?;
    p.expect_token(Token::Semi)?;
    if p.peek().is_some() {
        return Err(CadError::invalid_input(
            "step.trailer",
            "unexpected trailing tokens after END-ISO-10303-21;",
        ));
    }

    // Dangling reference and cycle checks
    check_refs_and_cycles(&entities)?;

    Ok(ParsedStepFile { schema, entities })
}

fn collect_arg_refs(arg: &StepArg, out: &mut Vec<u64>) {
    let mut stack = vec![arg];
    while let Some(cur) = stack.pop() {
        match cur {
            StepArg::Ref(id) => out.push(*id),
            StepArg::List(items) => {
                for item in items {
                    stack.push(item);
                }
            }
            StepArg::TypedValue(_type_name, inner) => {
                stack.push(inner);
            }
            _ => {}
        }
    }
}

fn check_refs_and_cycles(entities: &BTreeMap<u64, DataEntity>) -> Result<(), CadError> {
    let mut adj: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for (&id, ent) in entities {
        let mut refs = Vec::new();
        for part in &ent.parts {
            for arg in &part.args {
                collect_arg_refs(arg, &mut refs);
            }
        }
        for &r in &refs {
            if !entities.contains_key(&r) {
                return Err(CadError::invalid_input(
                    "step.ref",
                    format!("entity `#{id}` has dangling reference `#{r}`"),
                ));
            }
        }
        adj.insert(id, refs);
    }

    // Iterative DFS for cycle detection
    // state: 0 = unvisited, 1 = visiting, 2 = visited
    let mut state: BTreeMap<u64, u8> = BTreeMap::new();
    for &start in entities.keys() {
        if state.get(&start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(u64, usize)> = vec![(start, 0)];
        state.insert(start, 1);
        while let Some((node, idx)) = stack.pop() {
            let neighbors = &adj[&node];
            if idx < neighbors.len() {
                let nxt = neighbors[idx];
                stack.push((node, idx + 1));
                match state.get(&nxt).copied().unwrap_or(0) {
                    1 => {
                        return Err(CadError::invalid_input(
                            "step.cycle",
                            format!("cyclic STEP entity reference involving `#{nxt}`"),
                        ));
                    }
                    0 => {
                        state.insert(nxt, 1);
                        stack.push((nxt, 0));
                    }
                    _ => {}
                }
            } else {
                state.insert(node, 2);
            }
        }
    }
    Ok(())
}

// =========================================================================
// Unit Resolution & Entity Extraction
// =========================================================================

fn resolve_length_unit(entities: &BTreeMap<u64, DataEntity>) -> Result<(String, f64), CadError> {
    let mut found: Option<(String, f64)> = None;

    for ent in entities.values() {
        let Some(si) = ent.find_part("SI_UNIT") else {
            continue;
        };
        if si.args.len() != 2 {
            return Err(CadError::invalid_input(
                "step.unit",
                "SI_UNIT must have 2 arguments",
            ));
        }
        let is_metre = matches!(&si.args[1], StepArg::Enum(e) if e == "METRE");
        let is_length_unit = ent.has_part("LENGTH_UNIT") || is_metre;
        if !is_length_unit {
            continue;
        }
        if !is_metre {
            return Err(CadError::unsupported_format(
                "unsupported LENGTH_UNIT (expected METRE)",
            ));
        }
        let parsed = match &si.args[0] {
            StepArg::Enum(p) if p == "MILLI" => ("mm".to_string(), 1.0),
            StepArg::Unset => ("m".to_string(), 1000.0),
            other => {
                return Err(CadError::unsupported_format(format!(
                    "unsupported SI_UNIT prefix `{other:?}`"
                )));
            }
        };
        if let Some(prev) = &found {
            if prev != &parsed {
                return Err(CadError::unsupported_format(
                    "conflicting SI_UNIT length definitions",
                ));
            }
        } else {
            found = Some(parsed);
        }
    }

    found.ok_or_else(|| {
        CadError::unsupported_format("missing SI_UNIT length unit in STEP file")
    })
}

fn get_entity(entities: &BTreeMap<u64, DataEntity>, id: u64) -> Result<&DataEntity, CadError> {
    entities
        .get(&id)
        .ok_or_else(|| CadError::invalid_input("step.ref", format!("missing entity `#{id}`")))
}

fn arg_ref(arg: &StepArg, ctx: &str) -> Result<u64, CadError> {
    match arg {
        StepArg::Ref(id) => Ok(*id),
        _ => Err(CadError::invalid_input(ctx, "expected `#ref`")),
    }
}

fn arg_bool(arg: &StepArg, ctx: &str) -> Result<bool, CadError> {
    match arg {
        StepArg::Enum(e) if e == "T" => Ok(true),
        StepArg::Enum(e) if e == "F" => Ok(false),
        _ => Err(CadError::invalid_input(ctx, "expected `.T.` or `.F.`")),
    }
}

fn arg_float(arg: &StepArg, ctx: &str) -> Result<f64, CadError> {
    match arg {
        StepArg::Float(f) => Ok(*f),
        StepArg::Int(i) => Ok(*i as f64),
        _ => Err(CadError::invalid_input(ctx, "expected numeric value")),
    }
}

fn arg_usize(arg: &StepArg, ctx: &str) -> Result<usize, CadError> {
    match arg {
        StepArg::Int(i) if *i >= 0 => Ok(*i as usize),
        _ => Err(CadError::invalid_input(ctx, "expected non-negative integer")),
    }
}

fn arg_ref_list(arg: &StepArg, ctx: &str) -> Result<Vec<u64>, CadError> {
    match arg {
        StepArg::List(items) => items.iter().map(|a| arg_ref(a, ctx)).collect(),
        _ => Err(CadError::invalid_input(ctx, "expected list of `#ref`")),
    }
}

fn extract_cartesian_point(
    entities: &BTreeMap<u64, DataEntity>,
    id: u64,
    scale: f64,
    config: &BrepConfig,
) -> Result<Vec3, CadError> {
    let ent = get_entity(entities, id)?;
    let part = ent.find_part("CARTESIAN_POINT").ok_or_else(|| {
        CadError::invalid_input("step.point", format!("`#{id}` is not CARTESIAN_POINT"))
    })?;
    if part.args.len() != 2 {
        return Err(CadError::invalid_input(
            "step.point",
            "CARTESIAN_POINT requires 2 args",
        ));
    }
    let coords = match &part.args[1] {
        StepArg::List(l) if l.len() == 3 => l,
        _ => {
            return Err(CadError::invalid_input(
                "step.point",
                "CARTESIAN_POINT requires 3 coordinates",
            ));
        }
    };
    let pt = [
        arg_float(&coords[0], "step.point.x")? * scale,
        arg_float(&coords[1], "step.point.y")? * scale,
        arg_float(&coords[2], "step.point.z")? * scale,
    ];
    check_vec3_bounded(pt, config.coord_abs_max_mm, "step.cartesian_point")
}

fn extract_direction(entities: &BTreeMap<u64, DataEntity>, id: u64) -> Result<Vec3, CadError> {
    let ent = get_entity(entities, id)?;
    let part = ent.find_part("DIRECTION").ok_or_else(|| {
        CadError::invalid_input("step.dir", format!("`#{id}` is not DIRECTION"))
    })?;
    if part.args.len() != 2 {
        return Err(CadError::invalid_input(
            "step.dir",
            "DIRECTION requires 2 args",
        ));
    }
    let coords = match &part.args[1] {
        StepArg::List(l) if l.len() == 3 => l,
        _ => {
            return Err(CadError::invalid_input(
                "step.dir",
                "DIRECTION requires 3 components",
            ));
        }
    };
    let d = [
        arg_float(&coords[0], "step.dir.x")?,
        arg_float(&coords[1], "step.dir.y")?,
        arg_float(&coords[2], "step.dir.z")?,
    ];
    normalize3(d, "step.direction")
}

fn extract_axis2(
    entities: &BTreeMap<u64, DataEntity>,
    id: u64,
    scale: f64,
    config: &BrepConfig,
) -> Result<(Vec3, Vec3, Vec3), CadError> {
    let ent = get_entity(entities, id)?;
    let part = ent.find_part("AXIS2_PLACEMENT_3D").ok_or_else(|| {
        CadError::invalid_input("step.axis2", format!("`#{id}` is not AXIS2_PLACEMENT_3D"))
    })?;
    if part.args.len() < 2 || part.args.len() > 4 {
        return Err(CadError::invalid_input(
            "step.axis2",
            "AXIS2_PLACEMENT_3D requires 2..=4 args",
        ));
    }
    let origin = extract_cartesian_point(entities, arg_ref(&part.args[1], "axis2.loc")?, scale, config)?;
    let axis = if part.args.len() >= 3 && !matches!(part.args[2], StepArg::Unset) {
        extract_direction(entities, arg_ref(&part.args[2], "axis2.axis")?)?
    } else {
        [0.0, 0.0, 1.0]
    };
    let ref_raw = if part.args.len() >= 4 && !matches!(part.args[3], StepArg::Unset) {
        extract_direction(entities, arg_ref(&part.args[3], "axis2.ref_dir")?)?
    } else {
        default_ortho_ref(axis)
    };
    let (u, _, n) = orthonormal_frame(axis, ref_raw, "step.axis2")?;
    Ok((origin, n, u))
}

fn extract_nurbs_surface(
    entities: &BTreeMap<u64, DataEntity>,
    ent: &DataEntity,
    scale: f64,
    config: &BrepConfig,
) -> Result<NurbsSurface, CadError> {
    let bsp = ent.find_part("B_SPLINE_SURFACE_WITH_KNOTS").ok_or_else(|| {
        CadError::unsupported_format("expected B_SPLINE_SURFACE_WITH_KNOTS")
    })?;
    let (deg_u, deg_v, ctrl_list, u_mults_arg, v_mults_arg, u_knots_arg, v_knots_arg) =
        if let Some(base) = ent.find_part("B_SPLINE_SURFACE") {
            if base.args.len() != 7 || bsp.args.len() != 5 {
                return Err(CadError::invalid_input(
                    "step.nurbs_surface",
                    "malformed complex B_SPLINE_SURFACE + B_SPLINE_SURFACE_WITH_KNOTS arguments",
                ));
            }
            (
                arg_usize(&base.args[0], "nurbs.deg_u")?,
                arg_usize(&base.args[1], "nurbs.deg_v")?,
                &base.args[2],
                &bsp.args[0],
                &bsp.args[1],
                &bsp.args[2],
                &bsp.args[3],
            )
        } else {
            if bsp.args.len() != 13 {
                return Err(CadError::invalid_input(
                    "step.nurbs_surface",
                    "standalone B_SPLINE_SURFACE_WITH_KNOTS requires 13 arguments",
                ));
            }
            (
                arg_usize(&bsp.args[1], "nurbs.deg_u")?,
                arg_usize(&bsp.args[2], "nurbs.deg_v")?,
                &bsp.args[3],
                &bsp.args[8],
                &bsp.args[9],
                &bsp.args[10],
                &bsp.args[11],
            )
        };

    let ctrl_rows = match ctrl_list {
        StepArg::List(rows) => rows,
        _ => {
            return Err(CadError::invalid_input(
                "step.nurbs_surface",
                "control_points_list must be a nested list",
            ));
        }
    };
    let mut poles = Vec::with_capacity(ctrl_rows.len());
    for row_arg in ctrl_rows {
        let row_refs = arg_ref_list(row_arg, "nurbs.ctrl_row")?;
        let mut row = Vec::with_capacity(row_refs.len());
        for pid in row_refs {
            row.push(extract_cartesian_point(entities, pid, scale, config)?);
        }
        poles.push(row);
    }

    let u_mults = match u_mults_arg {
        StepArg::List(l) => l
            .iter()
            .map(|a| arg_usize(a, "nurbs.u_mult"))
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(CadError::invalid_input("step.nurbs_surface", "invalid u_multiplicities")),
    };
    let v_mults = match v_mults_arg {
        StepArg::List(l) => l
            .iter()
            .map(|a| arg_usize(a, "nurbs.v_mult"))
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(CadError::invalid_input("step.nurbs_surface", "invalid v_multiplicities")),
    };
    let u_vals = match u_knots_arg {
        StepArg::List(l) => l
            .iter()
            .map(|a| arg_float(a, "nurbs.u_knot"))
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(CadError::invalid_input("step.nurbs_surface", "invalid u_knots")),
    };
    let v_vals = match v_knots_arg {
        StepArg::List(l) => l
            .iter()
            .map(|a| arg_float(a, "nurbs.v_knot"))
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(CadError::invalid_input("step.nurbs_surface", "invalid v_knots")),
    };

    let knots_u = expand_knots(&u_vals, &u_mults, config.max_nurbs_poles + config.max_nurbs_degree + 2)?;
    let knots_v = expand_knots(&v_vals, &v_mults, config.max_nurbs_poles + config.max_nurbs_degree + 2)?;

    let weights = if let Some(rat) = ent.find_part("RATIONAL_B_SPLINE_SURFACE") {
        if rat.args.len() != 1 {
            return Err(CadError::invalid_input(
                "step.nurbs_surface",
                "RATIONAL_B_SPLINE_SURFACE requires 1 weights_data argument",
            ));
        }
        let w_rows = match &rat.args[0] {
            StepArg::List(rows) => rows,
            _ => {
                return Err(CadError::invalid_input(
                    "step.nurbs_surface",
                    "weights_data must be a 2D list",
                ));
            }
        };
        let mut ws = Vec::with_capacity(w_rows.len());
        for row_arg in w_rows {
            let row_vals = match row_arg {
                StepArg::List(l) => l
                    .iter()
                    .map(|a| arg_float(a, "nurbs.weight"))
                    .collect::<Result<Vec<_>, _>>()?,
                _ => {
                    return Err(CadError::invalid_input(
                        "step.nurbs_surface",
                        "weight row must be a list",
                    ));
                }
            };
            ws.push(row_vals);
        }
        ws
    } else {
        let nv = poles.first().map(|r| r.len()).unwrap_or(0);
        vec![vec![1.0; nv]; poles.len()]
    };

    NurbsSurface::new(deg_u, deg_v, knots_u, knots_v, poles, weights, config)
}

fn extract_nurbs_curve(
    entities: &BTreeMap<u64, DataEntity>,
    ent: &DataEntity,
    scale: f64,
    config: &BrepConfig,
) -> Result<NurbsCurve, CadError> {
    let bsp = ent.find_part("B_SPLINE_CURVE_WITH_KNOTS").ok_or_else(|| {
        CadError::unsupported_format("expected B_SPLINE_CURVE_WITH_KNOTS")
    })?;
    let (deg, ctrl_list, mults_arg, knots_arg) =
        if let Some(base) = ent.find_part("B_SPLINE_CURVE") {
            if base.args.len() != 5 || bsp.args.len() != 3 {
                return Err(CadError::invalid_input(
                    "step.nurbs_curve",
                    "malformed complex B_SPLINE_CURVE + B_SPLINE_CURVE_WITH_KNOTS arguments",
                ));
            }
            (
                arg_usize(&base.args[0], "nurbs_curve.deg")?,
                &base.args[1],
                &bsp.args[0],
                &bsp.args[1],
            )
        } else {
            if bsp.args.len() != 9 {
                return Err(CadError::invalid_input(
                    "step.nurbs_curve",
                    "standalone B_SPLINE_CURVE_WITH_KNOTS requires 9 arguments",
                ));
            }
            (
                arg_usize(&bsp.args[1], "nurbs_curve.deg")?,
                &bsp.args[2],
                &bsp.args[6],
                &bsp.args[7],
            )
        };

    let pole_refs = arg_ref_list(ctrl_list, "nurbs_curve.poles")?;
    let mut poles = Vec::with_capacity(pole_refs.len());
    for pid in pole_refs {
        poles.push(extract_cartesian_point(entities, pid, scale, config)?);
    }
    let mults = match mults_arg {
        StepArg::List(l) => l
            .iter()
            .map(|a| arg_usize(a, "nurbs_curve.mult"))
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(CadError::invalid_input("step.nurbs_curve", "invalid knot_multiplicities")),
    };
    let kvals = match knots_arg {
        StepArg::List(l) => l
            .iter()
            .map(|a| arg_float(a, "nurbs_curve.knot"))
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(CadError::invalid_input("step.nurbs_curve", "invalid knots")),
    };
    let knots = expand_knots(&kvals, &mults, config.max_nurbs_poles + config.max_nurbs_degree + 2)?;

    let weights = if let Some(rat) = ent.find_part("RATIONAL_B_SPLINE_CURVE") {
        if rat.args.len() != 1 {
            return Err(CadError::invalid_input(
                "step.nurbs_curve",
                "RATIONAL_B_SPLINE_CURVE requires 1 weights_data argument",
            ));
        }
        match &rat.args[0] {
            StepArg::List(l) => l
                .iter()
                .map(|a| arg_float(a, "nurbs_curve.weight"))
                .collect::<Result<Vec<_>, _>>()?,
            _ => {
                return Err(CadError::invalid_input(
                    "step.nurbs_curve",
                    "curve weights_data must be a list",
                ));
            }
        }
    } else {
        vec![1.0; poles.len()]
    };

    NurbsCurve::new(deg, knots, poles, weights, config)
}

fn expand_knots(vals: &[f64], mults: &[usize], max_len: usize) -> Result<Vec<f64>, CadError> {
    if vals.len() != mults.len() {
        return Err(CadError::invalid_input(
            "step.knots",
            "knot values and multiplicities length mismatch",
        ));
    }
    let mut out = Vec::new();
    for (&v, &m) in vals.iter().zip(mults.iter()) {
        if out.len().saturating_add(m) > max_len {
            return Err(CadError::resource_limit("expanded knot vector exceeds limit"));
        }
        for _ in 0..m {
            out.push(v);
        }
    }
    Ok(out)
}

pub fn import_step_solid(step_text: &str, config: &BrepConfig) -> Result<StepImportReport, CadError> {
    let parsed = parse_step_document(step_text, config)?;
    let (unit_name, scale) = resolve_length_unit(&parsed.entities)?;

    // Reject OPEN_SHELL when importing a solid
    for ent in parsed.entities.values() {
        if ent.has_part("OPEN_SHELL") {
            return Err(CadError::topology(
                "OPEN_SHELL is not a closed solid; solid import rejected",
            ));
        }
    }

    let msb_entities: Vec<&DataEntity> = parsed
        .entities
        .values()
        .filter(|e| e.has_part("MANIFOLD_SOLID_BREP"))
        .collect();
    if msb_entities.len() != 1 {
        return Err(CadError::topology(format!(
            "expected exactly 1 MANIFOLD_SOLID_BREP root, found {}",
            msb_entities.len()
        )));
    }
    let msb_part = msb_entities[0].find_part("MANIFOLD_SOLID_BREP").unwrap();
    if msb_part.args.len() != 2 {
        return Err(CadError::invalid_input(
            "step.msb",
            "MANIFOLD_SOLID_BREP requires 2 arguments",
        ));
    }
    let shell_id = arg_ref(&msb_part.args[1], "step.msb.shell")?;
    let shell_ent = get_entity(&parsed.entities, shell_id)?;
    let shell_part = shell_ent.find_part("CLOSED_SHELL").ok_or_else(|| {
        CadError::topology("MANIFOLD_SOLID_BREP must reference a CLOSED_SHELL")
    })?;
    if shell_part.args.len() != 2 {
        return Err(CadError::invalid_input(
            "step.closed_shell",
            "CLOSED_SHELL requires 2 arguments",
        ));
    }
    let face_ids = arg_ref_list(&shell_part.args[1], "closed_shell.faces")?;

    let mut vertex_cache: BTreeMap<u64, VertexId> = BTreeMap::new();
    let mut vertices: Vec<Vertex> = Vec::new();
    let mut edge_cache: BTreeMap<u64, EdgeId> = BTreeMap::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut faces: Vec<Face> = Vec::new();

    for (f_idx, &fid) in face_ids.iter().enumerate() {
        let fent = get_entity(&parsed.entities, fid)?;
        let fpart = fent
            .find_part("ADVANCED_FACE")
            .or_else(|| fent.find_part("FACE_SURFACE"))
            .ok_or_else(|| {
                CadError::unsupported_format(format!(
                    "`#{fid}` must be ADVANCED_FACE or FACE_SURFACE"
                ))
            })?;
        if fpart.args.len() != 4 {
            return Err(CadError::invalid_input(
                "step.face",
                "ADVANCED_FACE requires 4 arguments",
            ));
        }

        let bound_ids = arg_ref_list(&fpart.args[1], "face.bounds")?;
        if bound_ids.is_empty() {
            return Err(CadError::topology(format!("face `#{fid}` has zero bounds")));
        }

        let mut outer_loop: Option<EdgeLoop> = None;
        let mut inner_loops: Vec<EdgeLoop> = Vec::new();
        let mut pending_bounds: Vec<EdgeLoop> = Vec::new();

        for &bid in &bound_ids {
            let bent = get_entity(&parsed.entities, bid)?;
            let (is_outer, bpart) = if let Some(p) = bent.find_part("FACE_OUTER_BOUND") {
                (true, p)
            } else if let Some(p) = bent.find_part("FACE_BOUND") {
                (false, p)
            } else {
                return Err(CadError::unsupported_format(format!(
                    "`#{bid}` must be FACE_OUTER_BOUND or FACE_BOUND"
                )));
            };
            if bpart.args.len() != 3 {
                return Err(CadError::invalid_input(
                    "step.bound",
                    "FACE_BOUND requires 3 arguments",
                ));
            }
            let loop_id = arg_ref(&bpart.args[1], "bound.loop")?;
            let bound_orient = arg_bool(&bpart.args[2], "bound.orientation")?;

            let lent = get_entity(&parsed.entities, loop_id)?;
            let lpart = lent.find_part("EDGE_LOOP").ok_or_else(|| {
                CadError::unsupported_format(format!("`#{loop_id}` must be EDGE_LOOP"))
            })?;
            if lpart.args.len() != 2 {
                return Err(CadError::invalid_input(
                    "step.edge_loop",
                    "EDGE_LOOP requires 2 arguments",
                ));
            }
            let oe_ids = arg_ref_list(&lpart.args[1], "edge_loop.edges")?;
            let mut loop_edges = Vec::with_capacity(oe_ids.len());
            for oeid in oe_ids {
                let oe_ent = get_entity(&parsed.entities, oeid)?;
                let oe_part = oe_ent.find_part("ORIENTED_EDGE").ok_or_else(|| {
                    CadError::unsupported_format(format!("`#{oeid}` must be ORIENTED_EDGE"))
                })?;
                if oe_part.args.len() != 5 {
                    return Err(CadError::invalid_input(
                        "step.oriented_edge",
                        "ORIENTED_EDGE requires 5 arguments",
                    ));
                }
                let ec_id = arg_ref(&oe_part.args[3], "oriented_edge.edge_element")?;
                let orient = arg_bool(&oe_part.args[4], "oriented_edge.orientation")?;
                let edge_id = get_or_insert_edge(
                    &parsed.entities,
                    &mut vertex_cache,
                    &mut vertices,
                    &mut edge_cache,
                    &mut edges,
                    scale,
                    config,
                    ec_id,
                )?;
                loop_edges.push(OrientedEdge {
                    edge_id,
                    forward: orient,
                });
            }
            if !bound_orient {
                loop_edges.reverse();
                for oe in &mut loop_edges {
                    oe.forward = !oe.forward;
                }
            }
            let eloop = EdgeLoop { edges: loop_edges };
            if is_outer {
                if outer_loop.is_some() {
                    return Err(CadError::topology(format!(
                        "face `#{fid}` has multiple FACE_OUTER_BOUNDs"
                    )));
                }
                outer_loop = Some(eloop);
            } else {
                pending_bounds.push(eloop);
            }
        }

        let outer = if let Some(ol) = outer_loop {
            inner_loops = pending_bounds;
            ol
        } else if pending_bounds.len() == 1 {
            pending_bounds.into_iter().next().unwrap()
        } else {
            return Err(CadError::topology(format!(
                "face `#{fid}` has multiple bounds without FACE_OUTER_BOUND"
            )));
        };

        let surf_id = arg_ref(&fpart.args[2], "face.surface")?;
        let same_sense = arg_bool(&fpart.args[3], "face.same_sense")?;
        let sent = get_entity(&parsed.entities, surf_id)?;
        let surface = if let Some(pl) = sent.find_part("PLANE") {
            if pl.args.len() != 2 {
                return Err(CadError::invalid_input("step.plane", "PLANE requires 2 args"));
            }
            let (origin, normal, ref_dir) = extract_axis2(
                &parsed.entities,
                arg_ref(&pl.args[1], "plane.pos")?,
                scale,
                config,
            )?;
            SurfaceGeom::Plane {
                origin,
                normal,
                ref_dir,
            }
        } else if let Some(cyl) = sent.find_part("CYLINDRICAL_SURFACE") {
            if cyl.args.len() != 3 {
                return Err(CadError::invalid_input(
                    "step.cylinder",
                    "CYLINDRICAL_SURFACE requires 3 args",
                ));
            }
            let (origin, axis, ref_dir) = extract_axis2(
                &parsed.entities,
                arg_ref(&cyl.args[1], "cylinder.pos")?,
                scale,
                config,
            )?;
            let radius = arg_float(&cyl.args[2], "cylinder.radius")? * scale;
            SurfaceGeom::Cylinder {
                origin,
                axis,
                ref_dir,
                radius,
            }
        } else if sent.has_part("B_SPLINE_SURFACE_WITH_KNOTS") {
            SurfaceGeom::Nurbs(extract_nurbs_surface(&parsed.entities, sent, scale, config)?)
        } else {
            return Err(CadError::unsupported_format(format!(
                "unsupported face surface in `#{surf_id}`"
            )));
        };

        faces.push(Face {
            id: FaceId((f_idx + 1) as u64),
            surface,
            same_sense,
            outer_loop: outer,
            inner_loops,
            tag: Some(SemanticTag {
                feature_id: 0,
                role: TopoRole::Imported(f_idx as u32),
                local_id: f_idx as u32,
            }),
        });
    }

    let solid = Solid::from_parts(allocate_solid_id(), 1, vertices, edges, faces, config)?;

    Ok(StepImportReport {
        schema: parsed.schema,
        unit_name,
        unit_scale_to_mm: scale,
        root_count: 1,
        solid,
    })
}

pub fn import_step_nurbs_surface(
    step_text: &str,
    config: &BrepConfig,
) -> Result<StepSurfaceReport, CadError> {
    let parsed = parse_step_document(step_text, config)?;
    let (unit_name, scale) = resolve_length_unit(&parsed.entities)?;

    let nurbs_entities: Vec<&DataEntity> = parsed
        .entities
        .values()
        .filter(|e| e.has_part("B_SPLINE_SURFACE_WITH_KNOTS"))
        .collect();
    if nurbs_entities.len() != 1 {
        return Err(CadError::invalid_input(
            "step.nurbs_surface",
            format!(
                "expected exactly 1 B_SPLINE_SURFACE_WITH_KNOTS surface, found {}",
                nurbs_entities.len()
            ),
        ));
    }

    let surface = extract_nurbs_surface(&parsed.entities, nurbs_entities[0], scale, config)?;
    Ok(StepSurfaceReport {
        schema: parsed.schema,
        unit_name,
        unit_scale_to_mm: scale,
        surface,
    })
}

fn get_or_insert_vertex(
    entities: &BTreeMap<u64, DataEntity>,
    vertex_cache: &mut BTreeMap<u64, VertexId>,
    vertices: &mut Vec<Vertex>,
    scale: f64,
    config: &BrepConfig,
    step_vid: u64,
) -> Result<VertexId, CadError> {
    if let Some(&vid) = vertex_cache.get(&step_vid) {
        return Ok(vid);
    }
    let vent = get_entity(entities, step_vid)?;
    let vp = vent.find_part("VERTEX_POINT").ok_or_else(|| {
        CadError::invalid_input("step.vertex", format!("`#{step_vid}` is not VERTEX_POINT"))
    })?;
    if vp.args.len() != 2 {
        return Err(CadError::invalid_input(
            "step.vertex",
            "VERTEX_POINT requires 2 arguments",
        ));
    }
    let pid = arg_ref(&vp.args[1], "vertex_point.geom")?;
    let pt = extract_cartesian_point(entities, pid, scale, config)?;
    let vid = VertexId((vertices.len() + 1) as u64);
    vertices.push(Vertex { id: vid, point: pt });
    vertex_cache.insert(step_vid, vid);
    Ok(vid)
}

#[allow(clippy::too_many_arguments)]
fn get_or_insert_edge(
    entities: &BTreeMap<u64, DataEntity>,
    vertex_cache: &mut BTreeMap<u64, VertexId>,
    vertices: &mut Vec<Vertex>,
    edge_cache: &mut BTreeMap<u64, EdgeId>,
    edges: &mut Vec<Edge>,
    scale: f64,
    config: &BrepConfig,
    step_eid: u64,
) -> Result<EdgeId, CadError> {
    if let Some(&eid) = edge_cache.get(&step_eid) {
        return Ok(eid);
    }
    let eent = get_entity(entities, step_eid)?;
    let ec = eent.find_part("EDGE_CURVE").ok_or_else(|| {
        CadError::invalid_input("step.edge", format!("`#{step_eid}` is not EDGE_CURVE"))
    })?;
    if ec.args.len() != 5 {
        return Err(CadError::invalid_input(
            "step.edge",
            "EDGE_CURVE requires 5 arguments",
        ));
    }
    let v_start = get_or_insert_vertex(
        entities,
        vertex_cache,
        vertices,
        scale,
        config,
        arg_ref(&ec.args[1], "edge_curve.start")?,
    )?;
    let v_end = get_or_insert_vertex(
        entities,
        vertex_cache,
        vertices,
        scale,
        config,
        arg_ref(&ec.args[2], "edge_curve.end")?,
    )?;
    let geom_id = arg_ref(&ec.args[3], "edge_curve.geom")?;
    let same_sense = arg_bool(&ec.args[4], "edge_curve.same_sense")?;

    let p_start = vertices[(v_start.0 - 1) as usize].point;
    let p_end = vertices[(v_end.0 - 1) as usize].point;

    let gent = get_entity(entities, geom_id)?;
    let (curve, t_start, t_end) = if let Some(line) = gent.find_part("LINE") {
        if line.args.len() != 3 {
            return Err(CadError::invalid_input("step.line", "LINE requires 3 args"));
        }
        let _line_pnt = extract_cartesian_point(
            entities,
            arg_ref(&line.args[1], "line.pnt")?,
            scale,
            config,
        )?;
        let vec_ent = get_entity(entities, arg_ref(&line.args[2], "line.vec")?)?;
        let vec_part = vec_ent.find_part("VECTOR").ok_or_else(|| {
            CadError::invalid_input("step.line", "LINE direction must be VECTOR")
        })?;
        if vec_part.args.len() != 3 {
            return Err(CadError::invalid_input("step.vector", "VECTOR requires 3 args"));
        }
        let dir_raw = extract_direction(
            entities,
            arg_ref(&vec_part.args[1], "vector.dir")?,
        )?;
        let mag = arg_float(&vec_part.args[2], "vector.mag")?;
        if mag <= 0.0 {
            return Err(CadError::invalid_input("step.vector", "VECTOR magnitude must be > 0"));
        }
        let len = dist3(p_start, p_end);
        if len < config.length_min_mm {
            return Err(CadError::topology("LINE edge shorter than length_min_mm"));
        }
        let dir = normalize3(sub3(p_end, p_start), "step.line.dir")?;
        let cross_vec = cross3(dir, dir_raw);
        let cross_norm = dot3(cross_vec, cross_vec).sqrt();
        if cross_norm > 1e-4 {
            return Err(CadError::invalid_input(
                "step.line",
                format!("LINE direction is not collinear with edge endpoints (cross={cross_norm})"),
            ));
        }
        (
            CurveGeom::Line {
                origin: p_start,
                dir,
            },
            0.0,
            len,
        )
    } else if let Some(circ) = gent.find_part("CIRCLE") {
        if circ.args.len() != 3 {
            return Err(CadError::invalid_input("step.circle", "CIRCLE requires 3 args"));
        }
        let (center, axis_raw, ref_dir) = extract_axis2(
            entities,
            arg_ref(&circ.args[1], "circle.pos")?,
            scale,
            config,
        )?;
        let radius = arg_float(&circ.args[2], "circle.radius")? * scale;
        let axis = if same_sense {
            axis_raw
        } else {
            scale3(axis_raw, -1.0)
        };
        let y_axis = cross3(axis, ref_dir);
        let rel_s = sub3(p_start, center);
        let t0 = dot3(rel_s, y_axis).atan2(dot3(rel_s, ref_dir));
        let (ts, te) = if v_start == v_end {
            (t0, t0 + 2.0 * PI)
        } else {
            let rel_e = sub3(p_end, center);
            let t1 = dot3(rel_e, y_axis).atan2(dot3(rel_e, ref_dir));
            let mut dt = (t1 - t0).rem_euclid(2.0 * PI);
            if dt <= 1e-9 {
                dt += 2.0 * PI;
            }
            (t0, t0 + dt)
        };
        (
            CurveGeom::Circle {
                center,
                axis,
                ref_dir,
                radius,
            },
            ts,
            te,
        )
    } else if gent.has_part("B_SPLINE_CURVE_WITH_KNOTS") {
        let mut nc = extract_nurbs_curve(entities, gent, scale, config)?;
        if !same_sense {
            nc = reverse_nurbs_curve(&nc, config)?;
        }
        let (ts, te) = nc.domain();
        (CurveGeom::Nurbs(nc), ts, te)
    } else {
        return Err(CadError::unsupported_format(format!(
            "unsupported edge curve geometry in `#{geom_id}`"
        )));
    };

    let eid = EdgeId((edges.len() + 1) as u64);
    edges.push(Edge {
        id: eid,
        start: v_start,
        end: v_end,
        curve,
        t_start,
        t_end,
        tag: Some(SemanticTag {
            feature_id: 0,
            role: TopoRole::Imported(edges.len() as u32),
            local_id: edges.len() as u32,
        }),
    });
    edge_cache.insert(step_eid, eid);
    Ok(eid)
}

fn reverse_nurbs_curve(curve: &NurbsCurve, config: &BrepConfig) -> Result<NurbsCurve, CadError> {
    let (t_min, t_max) = curve.domain();
    let poles: Vec<Vec3> = curve.poles.iter().copied().rev().collect();
    let weights: Vec<f64> = curve.weights.iter().copied().rev().collect();
    let knots: Vec<f64> = curve
        .knots
        .iter()
        .rev()
        .map(|&k| t_min + t_max - k)
        .collect();
    NurbsCurve::new(curve.degree, knots, poles, weights, config)
}

// =========================================================================
// AP214 ASCII Exporter
// =========================================================================

struct StepWriter {
    next_id: u64,
    lines: Vec<String>,
}

impl StepWriter {
    fn new() -> Self {
        Self {
            next_id: 1,
            lines: Vec::new(),
        }
    }

    fn emit(&mut self, body: String) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.lines.push(format!("#{id}={body};"));
        id
    }

    fn emit_point(&mut self, name: &str, p: Vec3) -> u64 {
        self.emit(format!(
            "CARTESIAN_POINT('{name}',({},{},{}))",
            fmt_f64(p[0]),
            fmt_f64(p[1]),
            fmt_f64(p[2])
        ))
    }

    fn emit_dir(&mut self, name: &str, d: Vec3) -> u64 {
        self.emit(format!(
            "DIRECTION('{name}',({},{},{}))",
            fmt_f64(d[0]),
            fmt_f64(d[1]),
            fmt_f64(d[2])
        ))
    }

    fn emit_axis2(&mut self, name: &str, origin: Vec3, axis: Vec3, ref_dir: Vec3) -> u64 {
        let pid = self.emit_point("", origin);
        let aid = self.emit_dir("", axis);
        let rid = self.emit_dir("", ref_dir);
        self.emit(format!("AXIS2_PLACEMENT_3D('{name}',#{pid},#{aid},#{rid})"))
    }

    fn emit_nurbs_surface(&mut self, surf: &NurbsSurface) -> u64 {
        let mut pole_rows = Vec::with_capacity(surf.poles.len());
        for row in &surf.poles {
            let mut row_refs = Vec::with_capacity(row.len());
            for &pt in row {
                let pid = self.emit_point("", pt);
                row_refs.push(format!("#{pid}"));
            }
            pole_rows.push(format!("({})", row_refs.join(",")));
        }
        let (u_vals, u_mults) = compress_knots(&surf.knots_u);
        let (v_vals, v_mults) = compress_knots(&surf.knots_v);

        let u_mults_s = u_mults
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let v_mults_s = v_mults
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let u_vals_s = u_vals
            .iter()
            .map(|&k| fmt_f64(k))
            .collect::<Vec<_>>()
            .join(",");
        let v_vals_s = v_vals
            .iter()
            .map(|&k| fmt_f64(k))
            .collect::<Vec<_>>()
            .join(",");
        let w_rows_s = surf
            .weights
            .iter()
            .map(|row| {
                let items = row
                    .iter()
                    .map(|&w| fmt_f64(w))
                    .collect::<Vec<_>>()
                    .join(",");
                format!("({items})")
            })
            .collect::<Vec<_>>()
            .join(",");

        self.emit(format!(
            "( BOUNDED_SURFACE() B_SPLINE_SURFACE({},{},({}),.UNSPECIFIED.,.F.,.F.,.F.) B_SPLINE_SURFACE_WITH_KNOTS(({u_mults_s}),({v_mults_s}),({u_vals_s}),({v_vals_s}),.UNSPECIFIED.) GEOMETRIC_REPRESENTATION_ITEM() RATIONAL_B_SPLINE_SURFACE(({w_rows_s})) REPRESENTATION_ITEM('') SURFACE() )",
            surf.degree_u,
            surf.degree_v,
            pole_rows.join(",")
        ))
    }

    fn emit_nurbs_curve(&mut self, curve: &NurbsCurve) -> u64 {
        let mut pole_refs = Vec::with_capacity(curve.poles.len());
        for &pt in &curve.poles {
            let pid = self.emit_point("", pt);
            pole_refs.push(format!("#{pid}"));
        }
        let (k_vals, k_mults) = compress_knots(&curve.knots);
        let mults_s = k_mults
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let vals_s = k_vals
            .iter()
            .map(|&k| fmt_f64(k))
            .collect::<Vec<_>>()
            .join(",");
        let weights_s = curve
            .weights
            .iter()
            .map(|&w| fmt_f64(w))
            .collect::<Vec<_>>()
            .join(",");

        self.emit(format!(
            "( BOUNDED_CURVE() B_SPLINE_CURVE({},({}),.UNSPECIFIED.,.F.,.F.) B_SPLINE_CURVE_WITH_KNOTS(({mults_s}),({vals_s}),.UNSPECIFIED.) CURVE() GEOMETRIC_REPRESENTATION_ITEM() RATIONAL_B_SPLINE_CURVE(({weights_s})) REPRESENTATION_ITEM('') )",
            curve.degree,
            pole_refs.join(",")
        ))
    }

    fn emit_common_context(&mut self) -> (u64, u64, u64) {
        let app_ctx = self.emit("APPLICATION_CONTEXT('automotive design')".to_string());
        let _apd = self.emit(format!(
            "APPLICATION_PROTOCOL_DEFINITION('international standard','automotive_design',2000,#{app_ctx})"
        ));
        let prod_ctx = self.emit(format!(
            "PRODUCT_CONTEXT('',# {app_ctx},'mechanical')"
        ).replace("# ", "#"));
        let prod = self.emit(format!("PRODUCT('part','part','',(#{prod_ctx}))"));
        let pdf = self.emit(format!("PRODUCT_DEFINITION_FORMATION('','',#{prod})"));
        let pdc = self.emit(format!(
            "PRODUCT_DEFINITION_CONTEXT('part definition',#{app_ctx},'design')"
        ));
        let pd = self.emit(format!("PRODUCT_DEFINITION('design','',#{pdf},#{pdc})"));
        let pds = self.emit(format!("PRODUCT_DEFINITION_SHAPE('','',#{pd})"));

        let len_unit = self.emit(
            "( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.) )".to_string(),
        );
        let ang_unit = self.emit(
            "( NAMED_UNIT(*) PLANE_ANGLE_UNIT() SI_UNIT($,.RADIAN.) )".to_string(),
        );
        let sol_unit = self.emit(
            "( NAMED_UNIT(*) SI_UNIT($,.STERADIAN.) SOLID_ANGLE_UNIT() )".to_string(),
        );
        let unc = self.emit(format!(
            "UNCERTAINTY_MEASURE_WITH_UNIT(LENGTH_MEASURE(1.E-06),#{len_unit},'distance_accuracy_value','confusion accuracy')"
        ));
        let geom_ctx = self.emit(format!(
            "( GEOMETRIC_REPRESENTATION_CONTEXT(3) GLOBAL_UNCERTAINTY_ASSIGNED_CONTEXT((#{unc})) GLOBAL_UNIT_ASSIGNED_CONTEXT((#{len_unit},#{ang_unit},#{sol_unit})) REPRESENTATION_CONTEXT('Context #1','3D Context with UNIT and UNCERTAINTY') )"
        ));
        let root_axis = self.emit_axis2("", [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]);
        (pds, geom_ctx, root_axis)
    }

    fn finish(self, config: &BrepConfig) -> Result<String, CadError> {
        let mut out = String::with_capacity(self.lines.len() * 64 + 512);
        out.push_str("ISO-10303-21;\n");
        out.push_str("HEADER;\n");
        out.push_str("FILE_DESCRIPTION(('Broadsword Forge Node 3.10 AP214 Export'),'2;1');\n");
        out.push_str(
            "FILE_NAME('export.step','2026-12-06T00:00:00',('Broadsword'),('Broadsword'),'brep-kernel','brep-kernel','');\n",
        );
        out.push_str("FILE_SCHEMA(('AUTOMOTIVE_DESIGN { 1 0 10303 214 1 1 1 1 }'));\n");
        out.push_str("ENDSEC;\n");
        out.push_str("DATA;\n");
        for line in self.lines {
            out.push_str(&line);
            out.push('\n');
        }
        out.push_str("ENDSEC;\n");
        out.push_str("END-ISO-10303-21;\n");
        if out.len() > config.max_output_bytes as usize {
            return Err(CadError::resource_limit(format!(
                "exported STEP {} bytes exceeds max_output_bytes={}",
                out.len(),
                config.max_output_bytes
            )));
        }
        Ok(out)
    }
}

pub fn export_step_solid(solid: &Solid, config: &BrepConfig) -> Result<String, CadError> {
    solid.validate(config)?;
    let mut w = StepWriter::new();
    let (pds, geom_ctx, root_axis) = w.emit_common_context();

    let mut vert_map: BTreeMap<VertexId, u64> = BTreeMap::new();
    for v in solid.vertices() {
        let pid = w.emit_point("", v.point);
        let vid = w.emit(format!("VERTEX_POINT('',#{pid})"));
        vert_map.insert(v.id, vid);
    }

    let mut edge_map: BTreeMap<EdgeId, u64> = BTreeMap::new();
    for e in solid.edges() {
        let vs = vert_map[&e.start];
        let ve = vert_map[&e.end];
        let geom_id = match &e.curve {
            CurveGeom::Line { origin, dir } => {
                let pid = w.emit_point("", *origin);
                let did = w.emit_dir("", *dir);
                let vec_id = w.emit(format!("VECTOR('',#{did},1.)"));
                w.emit(format!("LINE('',#{pid},#{vec_id})"))
            }
            CurveGeom::Circle {
                center,
                axis,
                ref_dir,
                radius,
            } => {
                let ax_id = w.emit_axis2("", *center, *axis, *ref_dir);
                w.emit(format!("CIRCLE('',#{ax_id},{})", fmt_f64(*radius)))
            }
            CurveGeom::Nurbs(curve) => w.emit_nurbs_curve(curve),
        };
        let ec_id = w.emit(format!("EDGE_CURVE('',#{vs},#{ve},#{geom_id},.T.)"));
        edge_map.insert(e.id, ec_id);
    }

    let mut face_ids = Vec::with_capacity(solid.faces().len());
    for f in solid.faces() {
        let mut bound_ids = Vec::new();
        let emit_loop = |w: &mut StepWriter, lp: &EdgeLoop, is_outer: bool| -> u64 {
            let mut oe_refs = Vec::with_capacity(lp.edges.len());
            for oe in &lp.edges {
                let ec_id = edge_map[&oe.edge_id];
                let orient = if oe.forward { ".T." } else { ".F." };
                let oeid = w.emit(format!("ORIENTED_EDGE('',*,*,#{ec_id},{orient})"));
                oe_refs.push(format!("#{oeid}"));
            }
            let el_id = w.emit(format!("EDGE_LOOP('',({}))", oe_refs.join(",")));
            if is_outer {
                w.emit(format!("FACE_OUTER_BOUND('',#{el_id},.T.)"))
            } else {
                w.emit(format!("FACE_BOUND('',#{el_id},.T.)"))
            }
        };

        bound_ids.push(format!("#{}", emit_loop(&mut w, &f.outer_loop, true)));
        for ilp in &f.inner_loops {
            bound_ids.push(format!("#{}", emit_loop(&mut w, ilp, false)));
        }

        let surf_id = match &f.surface {
            SurfaceGeom::Plane {
                origin,
                normal,
                ref_dir,
            } => {
                let ax_id = w.emit_axis2("", *origin, *normal, *ref_dir);
                w.emit(format!("PLANE('',#{ax_id})"))
            }
            SurfaceGeom::Cylinder {
                origin,
                axis,
                ref_dir,
                radius,
            } => {
                let ax_id = w.emit_axis2("", *origin, *axis, *ref_dir);
                w.emit(format!(
                    "CYLINDRICAL_SURFACE('',#{ax_id},{})",
                    fmt_f64(*radius)
                ))
            }
            SurfaceGeom::Nurbs(surf) => w.emit_nurbs_surface(surf),
        };
        let ss = if f.same_sense { ".T." } else { ".F." };
        let fid = w.emit(format!(
            "ADVANCED_FACE('',({}),#{surf_id},{ss})",
            bound_ids.join(",")
        ));
        face_ids.push(format!("#{fid}"));
    }

    let cs_id = w.emit(format!("CLOSED_SHELL('',({}))", face_ids.join(",")));
    let msb_id = w.emit(format!("MANIFOLD_SOLID_BREP('solid',#{cs_id})"));
    let absr = w.emit(format!(
        "ADVANCED_BREP_SHAPE_REPRESENTATION('',(#{msb_id},#{root_axis}),#{geom_ctx})"
    ));
    let _sdr = w.emit(format!("SHAPE_DEFINITION_REPRESENTATION(#{pds},#{absr})"));

    w.finish(config)
}

pub fn export_step_nurbs_surface(
    surface: &NurbsSurface,
    config: &BrepConfig,
) -> Result<String, CadError> {
    surface.validate(config)?;
    let mut w = StepWriter::new();
    let (pds, geom_ctx, root_axis) = w.emit_common_context();
    let surf_id = w.emit_nurbs_surface(surface);
    let sr = w.emit(format!(
        "SHAPE_REPRESENTATION('',(#{surf_id},#{root_axis}),#{geom_ctx})"
    ));
    let _sdr = w.emit(format!("SHAPE_DEFINITION_REPRESENTATION(#{pds},#{sr})"));
    w.finish(config)
}

fn compress_knots(knots: &[f64]) -> (Vec<f64>, Vec<usize>) {
    let mut vals: Vec<f64> = Vec::new();
    let mut mults: Vec<usize> = Vec::new();
    for &k in knots {
        if let Some(&last) = vals.last() {
            let diff: f64 = k - last;
            if diff.abs() == 0.0 {
                *mults.last_mut().unwrap() += 1;
                continue;
            }
        }
        vals.push(k);
        mults.push(1);
    }
    (vals, mults)
}

fn fmt_f64(v: f64) -> String {
    let clean = if v == 0.0 { 0.0 } else { v };
    let s = format!("{clean}");
    if s.contains('.') {
        s
    } else if let Some((m, e)) = s.split_once('e') {
        format!("{m}.e{e}")
    } else if let Some((m, e)) = s.split_once('E') {
        format!("{m}.E{e}")
    } else {
        format!("{s}.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fillet::fillet_edge;
    use crate::brep::{Axis, EdgePredicate};
    use std::path::PathBuf;

    fn test_config() -> BrepConfig {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        BrepConfig::load_from_crate_dir(&crate_dir).unwrap()
    }

    #[test]
    fn round_trip_filleted_box_and_nurbs_sector_and_surface() {
        let cfg = test_config();
        let b = Solid::box_mm(20.0, 30.0, 40.0, &cfg).unwrap();
        let eh = b
            .select_edge(&EdgePredicate::AxisAlignedThrough {
                axis: Axis::Z,
                coord_a: 20.0,
                coord_b: 30.0,
                tol: 1e-6,
            })
            .unwrap();
        let filleted = fillet_edge(&b, eh, 2.0, &cfg).unwrap();
        let step_s = export_step_solid(&filleted, &cfg).unwrap();
        let rep = import_step_solid(&step_s, &cfg).unwrap();
        assert_eq!(rep.root_count, 1);
        assert_eq!(rep.unit_name, "mm");
        let mp1 = filleted.mass_properties().unwrap();
        let mp2 = rep.solid.mass_properties().unwrap();
        assert!((mp1.volume_mm3 - mp2.volume_mm3).abs() < 1e-8);
        assert!((mp1.surface_area_mm2 - mp2.surface_area_mm2).abs() < 1e-8);

        // NURBS curved solid round-trip
        let sector = Solid::make_nurbs_sector_solid(10.0, 20.0, &cfg).unwrap();
        let sector_step = export_step_solid(&sector, &cfg).unwrap();
        let sector_rep = import_step_solid(&sector_step, &cfg).unwrap();
        let smp1 = sector.mass_properties().unwrap();
        let smp2 = sector_rep.solid.mass_properties().unwrap();
        assert!((smp1.volume_mm3 - smp2.volume_mm3).abs() < 1e-8);

        // Standalone NURBS surface round-trip
        let patch = NurbsSurface::subdivided_quarter_cylinder_patch(10.0, 20.0, &cfg).unwrap();
        let surf_step = export_step_nurbs_surface(&patch, &cfg).unwrap();
        let surf_rep = import_step_nurbs_surface(&surf_step, &cfg).unwrap();
        assert_eq!(surf_rep.surface.knots_u, patch.knots_u);
        assert!(dist3(patch.evaluate(0.5, 0.5).unwrap(), surf_rep.surface.evaluate(0.5, 0.5).unwrap()) < 1e-12);
    }

    #[test]
    fn hostile_step_rejections() {
        let cfg = test_config();
        let b = Solid::box_mm(20.0, 30.0, 40.0, &cfg).unwrap();
        let valid_step = export_step_solid(&b, &cfg).unwrap();

        // 1. OPEN_SHELL must fail solid import
        let open_shell = valid_step.replace("CLOSED_SHELL", "OPEN_SHELL");
        assert!(matches!(
            import_step_solid(&open_shell, &cfg),
            Err(CadError::TopologyError { .. })
        ));

        // 2. Unknown entity must fail UnsupportedFormat
        let bad_ent = valid_step.replace("CARTESIAN_POINT", "EXTERNAL_FILE_REF");
        assert!(matches!(
            import_step_solid(&bad_ent, &cfg),
            Err(CadError::UnsupportedFormat { .. })
        ));

        // 3. Unsupported schema must fail UnsupportedFormat
        let bad_schema = valid_step.replace("AUTOMOTIVE_DESIGN", "UNKNOWN_SCHEMA");
        assert!(matches!(
            import_step_solid(&bad_schema, &cfg),
            Err(CadError::UnsupportedFormat { .. })
        ));

        // 4. Metre scaling converts 0.02 x 0.03 x 0.04 m -> 24000 mm^3
        let box_m = Solid::box_mm(0.02, 0.03, 0.04, &cfg).unwrap();
        let metre_step = export_step_solid(&box_m, &cfg)
            .unwrap()
            .replace("SI_UNIT(.MILLI.,.METRE.)", "SI_UNIT($,.METRE.)");
        let m_rep = import_step_solid(&metre_step, &cfg).unwrap();
        assert_eq!(m_rep.unit_name, "m");
        assert_eq!(m_rep.unit_scale_to_mm, 1000.0);
        let m_mp = m_rep.solid.mass_properties().unwrap();
        assert!((m_mp.volume_mm3 - 24_000.0).abs() < 1e-8);

        // 5. Corrupt non-collinear LINE direction must fail InvalidInput
        let mut line_vec_dir_id: Option<String> = None;
        for line in valid_step.lines() {
            if line.contains("=VECTOR(") {
                let dref = line.split('#').nth(2).and_then(|s| s.split(',').next());
                if let Some(id_str) = dref {
                    line_vec_dir_id = Some(format!("#{id_str}=DIRECTION("));
                    break;
                }
            }
        }
        let target_prefix = line_vec_dir_id.expect("VECTOR direction in exported box STEP");
        let mut bad_line_step = String::new();
        for line in valid_step.lines() {
            if line.starts_with(&target_prefix) {
                if line.contains("(1.,0.,0.)") {
                    bad_line_step.push_str(&line.replace("(1.,0.,0.)", "(0.,0.,1.)"));
                } else {
                    bad_line_step.push_str(&line.replace("(0.,1.,0.)", "(1.,0.,0.)"));
                }
            } else {
                bad_line_step.push_str(line);
            }
            bad_line_step.push('\n');
        }
        assert!(matches!(
            import_step_solid(&bad_line_step, &cfg),
            Err(CadError::InvalidInput { .. })
        ));
    }
}
