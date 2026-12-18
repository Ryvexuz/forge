//! Versioned text layout file format v1 (`schema=1`), preserving dormant panels byte-for-byte.

use crate::dock::{DockError, DockNode, DockTree, PanelId, PanelSlot, SplitDir, RATIO_SCALE};
use core::fmt;
use std::collections::HashSet;

pub const MAX_LAYOUT_DEPTH: usize = 32;
pub const MAX_LAYOUT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub active_mode: String,
    pub perspectives: Vec<(String, DockTree)>,
}

impl Layout {
    pub fn perspective(&self, mode: &str) -> Option<&DockTree> {
        self.perspectives
            .iter()
            .find(|(m, _)| m == mode)
            .map(|(_, t)| t)
    }

    pub fn perspective_mut(&mut self, mode: &str) -> Option<&mut DockTree> {
        self.perspectives
            .iter_mut()
            .find(|(m, _)| m == mode)
            .map(|(_, t)| t)
    }

    pub fn active_tree(&self) -> Option<&DockTree> {
        self.perspective(&self.active_mode)
    }

    pub fn active_tree_mut(&mut self) -> Option<&mut DockTree> {
        let mode = self.active_mode.clone();
        self.perspective_mut(&mode)
    }

    /// Replace the perspective for `mode` (or append it), leaving every other perspective and its
    /// dormant panels untouched. The tree is validated before anything changes.
    pub fn set_perspective(&mut self, mode: &str, tree: DockTree) -> Result<(), LayoutError> {
        check_ident(mode)?;
        tree.validate()?;
        match self.perspective_mut(mode) {
            Some(existing) => *existing = tree,
            None => self.perspectives.push((mode.to_string(), tree)),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutError {
    EmptyInput,
    TooLarge { bytes: usize, max: usize },
    InvalidCarriageReturn,
    UnsupportedSchema(String),
    MissingHeader(&'static str),
    InvalidLine { line: usize, detail: String },
    InvalidRatio(String),
    InvalidRatioSum(u32),
    InvalidSplitChildren { line: usize },
    DuplicatePanelId(u64),
    DuplicateMode(String),
    UnknownActiveMode(String),
    InvalidHex(String),
    UnsafeIdentifier(String),
    MaxDepthExceeded { depth: usize, max: usize },
    Dock(DockError),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "empty layout file"),
            Self::TooLarge { bytes, max } => write!(f, "layout file {bytes} bytes exceeds {max}"),
            Self::InvalidCarriageReturn => write!(f, "CR (\\r) is forbidden in layout files"),
            Self::UnsupportedSchema(s) => write!(f, "unsupported layout schema '{s}'"),
            Self::MissingHeader(k) => write!(f, "missing required header '{k}'"),
            Self::InvalidLine { line, detail } => write!(f, "line {line}: {detail}"),
            Self::InvalidRatio(s) => write!(f, "invalid ratio '{s}'"),
            Self::InvalidRatioSum(s) => write!(f, "split ratios sum to {s}, expected 65536"),
            Self::InvalidSplitChildren { line } => {
                write!(f, "line {line}: split requires at least two children")
            }
            Self::DuplicatePanelId(id) => write!(f, "duplicate panel id {id}"),
            Self::DuplicateMode(m) => write!(f, "duplicate perspective mode '{m}'"),
            Self::UnknownActiveMode(m) => write!(f, "active mode '{m}' has no perspective"),
            Self::InvalidHex(s) => write!(f, "invalid state hex '{s}'"),
            Self::UnsafeIdentifier(s) => write!(f, "unsafe identifier '{s}'"),
            Self::MaxDepthExceeded { depth, max } => {
                write!(f, "nesting depth {depth} exceeds maximum {max}")
            }
            Self::Dock(e) => write!(f, "dock validation error: {e}"),
        }
    }
}

impl std::error::Error for LayoutError {}

impl From<DockError> for LayoutError {
    fn from(err: DockError) -> Self {
        Self::Dock(err)
    }
}

pub fn save(layout: &Layout) -> String {
    let mut out = String::new();
    out.push_str("schema=1\n");
    out.push_str("active=");
    out.push_str(&layout.active_mode);
    out.push('\n');
    for (mode, tree) in &layout.perspectives {
        out.push_str("perspective ");
        out.push_str(mode);
        out.push('\n');
        write_node(&tree.root, 1, &mut out);
    }
    out
}

fn write_node(node: &DockNode, depth: usize, out: &mut String) {
    let indent = "  ".repeat(depth);
    match node {
        DockNode::Panel(slot) => {
            out.push_str(&indent);
            out.push_str("panel ");
            out.push_str(&slot.id.0.to_string());
            out.push(' ');
            out.push_str(&slot.kind);
            out.push(' ');
            write_hex(&slot.state, out);
            out.push('\n');
        }
        DockNode::Tabs { active, tabs } => {
            out.push_str(&indent);
            out.push_str("tabs ");
            out.push_str(&active.to_string());
            out.push('\n');
            for tab in tabs {
                write_node(&DockNode::Panel(tab.clone()), depth + 1, out);
            }
        }
        DockNode::Split {
            dir,
            ratios,
            children,
        } => {
            out.push_str(&indent);
            out.push_str("split ");
            out.push(match dir {
                SplitDir::Horizontal => 'h',
                SplitDir::Vertical => 'v',
            });
            for r in ratios {
                out.push(' ');
                out.push_str(&r.to_string());
            }
            out.push('\n');
            for child in children {
                write_node(child, depth + 1, out);
            }
        }
    }
}

fn write_hex(bytes: &[u8], out: &mut String) {
    if bytes.is_empty() {
        out.push('-');
        return;
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
}

fn decode_hex(s: &str) -> Result<Vec<u8>, LayoutError> {
    if s == "-" {
        return Ok(Vec::new());
    }
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return Err(LayoutError::InvalidHex(s.to_string()));
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0]).ok_or_else(|| LayoutError::InvalidHex(s.to_string()))?;
        let lo = hex_nibble(pair[1]).ok_or_else(|| LayoutError::InvalidHex(s.to_string()))?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn check_ident(field: &str) -> Result<(), LayoutError> {
    if field.is_empty()
        || field.contains('\\')
        || field.contains(':')
        || field.contains("..")
        || field.contains('\r')
        || field.contains('\n')
    {
        return Err(LayoutError::UnsafeIdentifier(field.to_string()));
    }
    Ok(())
}

pub fn load_into(target: &mut Layout, text: &str) -> Result<(), LayoutError> {
    let parsed = load(text)?;
    *target = parsed;
    Ok(())
}

pub fn load(text: &str) -> Result<Layout, LayoutError> {
    if text.len() > MAX_LAYOUT_BYTES {
        return Err(LayoutError::TooLarge {
            bytes: text.len(),
            max: MAX_LAYOUT_BYTES,
        });
    }
    if text.contains('\r') {
        return Err(LayoutError::InvalidCarriageReturn);
    }
    if text.trim().is_empty() {
        return Err(LayoutError::EmptyInput);
    }

    let raw_lines: Vec<&str> = text.split('\n').collect();
    let lines: Vec<(usize, &str)> = raw_lines
        .iter()
        .enumerate()
        .filter(|(idx, line)| !(*idx == raw_lines.len() - 1 && line.is_empty()))
        .map(|(idx, line)| (idx + 1, *line))
        .collect();

    if lines.is_empty() {
        return Err(LayoutError::EmptyInput);
    }

    let (line_no, first) = lines[0];
    let Some(schema_ver) = first.strip_prefix("schema=") else {
        return Err(LayoutError::MissingHeader("schema="));
    };
    if schema_ver != "1" {
        return Err(LayoutError::UnsupportedSchema(schema_ver.to_string()));
    }
    let _ = line_no;

    if lines.len() < 2 {
        return Err(LayoutError::MissingHeader("active="));
    }
    let (active_line_no, second) = lines[1];
    let Some(active_mode_str) = second.strip_prefix("active=") else {
        return Err(LayoutError::InvalidLine {
            line: active_line_no,
            detail: "expected active=<mode_id>".into(),
        });
    };
    check_ident(active_mode_str)?;
    let active_mode = active_mode_str.to_string();

    let mut pos = 2usize;
    let mut perspectives = Vec::new();
    let mut seen_modes = HashSet::new();
    while pos < lines.len() {
        let (ln, hdr) = lines[pos];
        let Some(mode_name) = hdr.strip_prefix("perspective ") else {
            return Err(LayoutError::InvalidLine {
                line: ln,
                detail: format!("expected 'perspective <mode>', got '{hdr}'"),
            });
        };
        check_ident(mode_name)?;
        if !seen_modes.insert(mode_name.to_string()) {
            return Err(LayoutError::DuplicateMode(mode_name.to_string()));
        }
        pos += 1;
        let mut seen_ids = HashSet::new();
        let root = parse_node(&lines, &mut pos, 1, &mut seen_ids)?;
        let tree = DockTree::from_root(root)?;
        perspectives.push((mode_name.to_string(), tree));
    }

    if perspectives.is_empty() || !seen_modes.contains(&active_mode) {
        return Err(LayoutError::UnknownActiveMode(active_mode));
    }

    Ok(Layout {
        active_mode,
        perspectives,
    })
}

fn parse_node(
    lines: &[(usize, &str)],
    pos: &mut usize,
    expected_depth: usize,
    seen_ids: &mut HashSet<u64>,
) -> Result<DockNode, LayoutError> {
    if expected_depth > MAX_LAYOUT_DEPTH {
        return Err(LayoutError::MaxDepthExceeded {
            depth: expected_depth,
            max: MAX_LAYOUT_DEPTH,
        });
    }
    let &(ln, line) = lines.get(*pos).ok_or_else(|| LayoutError::InvalidLine {
        line: lines.last().map(|l| l.0).unwrap_or(1),
        detail: "unexpected end of perspective".into(),
    })?;
    let expected_indent = expected_depth * 2;
    let actual_indent = line.bytes().take_while(|&b| b == b' ').count();
    if actual_indent != expected_indent {
        return Err(LayoutError::InvalidLine {
            line: ln,
            detail: format!("expected indentation {expected_indent}, got {actual_indent}"),
        });
    }
    let content = &line[actual_indent..];
    let parts: Vec<&str> = content.split(' ').collect();
    *pos += 1;

    match parts.first().copied() {
        Some("panel") => {
            if parts.len() != 4 {
                return Err(LayoutError::InvalidLine {
                    line: ln,
                    detail: "panel expects 3 arguments: <id> <kind> <state_hex>".into(),
                });
            }
            let id: u64 = parts[1].parse().map_err(|_| LayoutError::InvalidLine {
                line: ln,
                detail: format!("invalid panel id '{}'", parts[1]),
            })?;
            if id == 0 || !seen_ids.insert(id) {
                return Err(LayoutError::DuplicatePanelId(id));
            }
            check_ident(parts[2])?;
            let state = decode_hex(parts[3])?;
            Ok(DockNode::Panel(PanelSlot {
                id: PanelId(id),
                kind: parts[2].to_string(),
                state,
            }))
        }
        Some("tabs") => {
            if parts.len() != 2 {
                return Err(LayoutError::InvalidLine {
                    line: ln,
                    detail: "tabs expects 1 argument: <active_index>".into(),
                });
            }
            let active: usize = parts[1].parse().map_err(|_| LayoutError::InvalidLine {
                line: ln,
                detail: format!("invalid tab index '{}'", parts[1]),
            })?;
            let mut tabs = Vec::new();
            let child_indent = (expected_depth + 1) * 2;
            while let Some(&(_, next_line)) = lines.get(*pos) {
                let indent = next_line.bytes().take_while(|&b| b == b' ').count();
                if indent < child_indent {
                    break;
                }
                if indent != child_indent {
                    return Err(LayoutError::InvalidLine {
                        line: lines[*pos].0,
                        detail: "unexpected indentation inside tabs".into(),
                    });
                }
                match parse_node(lines, pos, expected_depth + 1, seen_ids)? {
                    DockNode::Panel(slot) => tabs.push(slot),
                    _ => {
                        return Err(LayoutError::InvalidLine {
                            line: ln,
                            detail: "tabs may only contain panel children".into(),
                        });
                    }
                }
            }
            if tabs.is_empty() || active >= tabs.len() {
                return Err(LayoutError::Dock(DockError::InvalidTabIndex {
                    active,
                    len: tabs.len(),
                }));
            }
            Ok(DockNode::Tabs { active, tabs })
        }
        Some("split") => {
            if parts.len() < 4 {
                return Err(LayoutError::InvalidSplitChildren { line: ln });
            }
            let dir = match parts[1] {
                "h" => SplitDir::Horizontal,
                "v" => SplitDir::Vertical,
                other => {
                    return Err(LayoutError::InvalidLine {
                        line: ln,
                        detail: format!("invalid split direction '{other}'"),
                    });
                }
            };
            let mut ratios = Vec::with_capacity(parts.len() - 2);
            let mut ratio_sum = 0u32;
            for r_str in &parts[2..] {
                let r: u32 = r_str
                    .parse()
                    .map_err(|_| LayoutError::InvalidRatio((*r_str).to_string()))?;
                if r == 0 || r >= RATIO_SCALE {
                    return Err(LayoutError::InvalidRatio((*r_str).to_string()));
                }
                ratio_sum = ratio_sum.saturating_add(r);
                ratios.push(r);
            }
            if ratio_sum != RATIO_SCALE {
                return Err(LayoutError::InvalidRatioSum(ratio_sum));
            }
            let mut children = Vec::with_capacity(ratios.len());
            for _ in 0..ratios.len() {
                let next_ln = lines.get(*pos).map(|l| l.0).unwrap_or(ln);
                let next_indent = lines
                    .get(*pos)
                    .map(|l| l.1.bytes().take_while(|&b| b == b' ').count())
                    .unwrap_or(0);
                if next_indent != (expected_depth + 1) * 2 {
                    return Err(LayoutError::InvalidSplitChildren { line: next_ln });
                }
                children.push(parse_node(lines, pos, expected_depth + 1, seen_ids)?);
            }
            if let Some(&(extra_ln, extra_line)) = lines.get(*pos) {
                let indent = extra_line.bytes().take_while(|&b| b == b' ').count();
                if indent >= (expected_depth + 1) * 2 {
                    return Err(LayoutError::InvalidLine {
                        line: extra_ln,
                        detail: "more split children than ratios".into(),
                    });
                }
            }
            Ok(DockNode::Split {
                dir,
                ratios,
                children,
            })
        }
        _ => Err(LayoutError::InvalidLine {
            line: ln,
            detail: format!("unknown node '{content}'"),
        }),
    }
}
