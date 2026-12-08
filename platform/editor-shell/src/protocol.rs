//! Language-neutral binary panel protocol v1 (messages, draw lists, registrations).

use core::fmt;

pub const PROTOCOL_VERSION: u8 = 1;
pub const MAX_MESSAGE_BYTES: usize = 1_048_576;
pub const MAX_STRING_BYTES: usize = 65_536;
pub const MAX_DRAW_CMDS: usize = 65_536;
pub const MAX_CLIP_DEPTH: usize = 64;
pub const MAX_CORE_EDITS: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    Truncated,
    UnsupportedVersion(u8),
    UnknownTag(u8),
    LengthExceedsLimit { len: usize, limit: usize },
    InvalidUtf8,
    TrailingBytes(usize),
    ClipDepthExceeded,
    InvalidBoolean(u8),
    ImageSizeMismatch { expected: usize, actual: usize },
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "protocol message truncated"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported protocol version {v}"),
            Self::UnknownTag(t) => write!(f, "unknown protocol tag {t}"),
            Self::LengthExceedsLimit { len, limit } => {
                write!(f, "protocol length {len} exceeds limit {limit}")
            }
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in protocol string"),
            Self::TrailingBytes(n) => write!(f, "{n} trailing bytes after protocol message"),
            Self::ClipDepthExceeded => write!(f, "clip stack depth exceeded or underflowed"),
            Self::InvalidBoolean(b) => write!(f, "invalid boolean byte {b}"),
            Self::ImageSizeMismatch { expected, actual } => {
                write!(f, "image byte count {actual} does not match expected {expected}")
            }
        }
    }
}

impl std::error::Error for ProtocolError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelInputMsg {
    MouseMove { x: i32, y: i32 },
    MouseButton { button: u8, down: bool, x: i32, y: i32 },
    Wheel { delta_x: i32, delta_y: i32, x: i32, y: i32 },
    Key { code: u32, down: bool, modifiers: u8 },
    Focus { focused: bool },
    Resize { w: i32, h: i32 },
    RestoreState { bytes: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrawCmd {
    Rect { x: i32, y: i32, w: i32, h: i32, rgba: u32 },
    Line { x0: i32, y0: i32, x1: i32, y1: i32, rgba: u32 },
    Glyphs { x: i32, y: i32, rgba: u32, cells: Vec<u8> },
    Image { x: i32, y: i32, w: u32, h: u32, rgba_bytes: Vec<u8> },
    ClipPush { x: i32, y: i32, w: i32, h: i32 },
    ClipPop,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrawList {
    pub commands: Vec<DrawCmd>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CoreValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Id(u64),
}

#[derive(Debug, Clone, PartialEq)]
pub enum CoreEdit {
    SetProperty { object_id: u64, key: String, value: CoreValue },
    SelectObject { object_id: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub mode_id: String,
    pub mode_name: String,
    pub group: String,
    pub panel_kinds: Vec<String>,
    pub tool_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PanelOutputMsg {
    Draw(DrawList),
    State(Vec<u8>),
    FocusPanel(u64),
    SelectCoreId(u64),
    ApplyEdits(Vec<CoreEdit>),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostCallKind {
    Describe = 1,
    Activate = 2,
    Draw = 3,
    Input = 4,
    SaveState = 5,
    RestoreState = 6,
}

impl HostCallKind {
    fn from_u8(v: u8) -> Result<Self, ProtocolError> {
        match v {
            1 => Ok(Self::Describe),
            2 => Ok(Self::Activate),
            3 => Ok(Self::Draw),
            4 => Ok(Self::Input),
            5 => Ok(Self::SaveState),
            6 => Ok(Self::RestoreState),
            other => Err(ProtocolError::UnknownTag(other)),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProtocolMsg {
    Input(PanelInputMsg),
    Output(PanelOutputMsg),
    Register(Registration),
    HostCall {
        kind: HostCallKind,
        panel_id: u64,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        payload: Vec<u8>,
    },
}

pub fn encode(msg: &ProtocolMsg) -> Result<Vec<u8>, ProtocolError> {
    let mut payload = Vec::with_capacity(64);
    let tag = match msg {
        ProtocolMsg::Input(input) => {
            encode_input(input, &mut payload)?;
            1u8
        }
        ProtocolMsg::Output(output) => {
            encode_output(output, &mut payload)?;
            2u8
        }
        ProtocolMsg::Register(reg) => {
            encode_registration(reg, &mut payload)?;
            3u8
        }
        ProtocolMsg::HostCall {
            kind,
            panel_id,
            x,
            y,
            w,
            h,
            payload: body,
        } => {
            payload.push(*kind as u8);
            payload.extend_from_slice(&panel_id.to_le_bytes());
            payload.extend_from_slice(&x.to_le_bytes());
            payload.extend_from_slice(&y.to_le_bytes());
            payload.extend_from_slice(&w.to_le_bytes());
            payload.extend_from_slice(&h.to_le_bytes());
            encode_bytes(body, &mut payload)?;
            4u8
        }
    };
    if payload.len() > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::LengthExceedsLimit {
            len: payload.len(),
            limit: MAX_MESSAGE_BYTES,
        });
    }
    let mut out = Vec::with_capacity(6 + payload.len());
    out.push(PROTOCOL_VERSION);
    out.push(tag);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn decode(bytes: &[u8]) -> Result<ProtocolMsg, ProtocolError> {
    if bytes.len() < 6 {
        return Err(ProtocolError::Truncated);
    }
    let version = bytes[0];
    if version != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion(version));
    }
    let tag = bytes[1];
    let payload_len = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]) as usize;
    if payload_len > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::LengthExceedsLimit {
            len: payload_len,
            limit: MAX_MESSAGE_BYTES,
        });
    }
    let rest = &bytes[6..];
    if rest.len() < payload_len {
        return Err(ProtocolError::Truncated);
    }
    if rest.len() > payload_len {
        return Err(ProtocolError::TrailingBytes(rest.len() - payload_len));
    }
    let mut rd = Reader::new(&rest[..payload_len]);
    let msg = match tag {
        1 => ProtocolMsg::Input(decode_input(&mut rd)?),
        2 => ProtocolMsg::Output(decode_output(&mut rd)?),
        3 => ProtocolMsg::Register(decode_registration(&mut rd)?),
        4 => {
            let kind = HostCallKind::from_u8(rd.u8()?)?;
            let panel_id = rd.u64()?;
            let x = rd.i32()?;
            let y = rd.i32()?;
            let w = rd.i32()?;
            let h = rd.i32()?;
            let payload = rd.bytes()?;
            ProtocolMsg::HostCall {
                kind,
                panel_id,
                x,
                y,
                w,
                h,
                payload,
            }
        }
        other => return Err(ProtocolError::UnknownTag(other)),
    };
    if !rd.is_empty() {
        return Err(ProtocolError::TrailingBytes(rd.remaining()));
    }
    Ok(msg)
}

fn encode_str(s: &str, out: &mut Vec<u8>) -> Result<(), ProtocolError> {
    if s.len() > MAX_STRING_BYTES {
        return Err(ProtocolError::LengthExceedsLimit {
            len: s.len(),
            limit: MAX_STRING_BYTES,
        });
    }
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn encode_bytes(b: &[u8], out: &mut Vec<u8>) -> Result<(), ProtocolError> {
    if b.len() > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::LengthExceedsLimit {
            len: b.len(),
            limit: MAX_MESSAGE_BYTES,
        });
    }
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
    Ok(())
}

fn encode_input(input: &PanelInputMsg, out: &mut Vec<u8>) -> Result<(), ProtocolError> {
    match input {
        PanelInputMsg::MouseMove { x, y } => {
            out.push(1);
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
        PanelInputMsg::MouseButton { button, down, x, y } => {
            out.push(2);
            out.push(*button);
            out.push(u8::from(*down));
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
        PanelInputMsg::Wheel { delta_x, delta_y, x, y } => {
            out.push(3);
            out.extend_from_slice(&delta_x.to_le_bytes());
            out.extend_from_slice(&delta_y.to_le_bytes());
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
        PanelInputMsg::Key { code, down, modifiers } => {
            out.push(4);
            out.extend_from_slice(&code.to_le_bytes());
            out.push(u8::from(*down));
            out.push(*modifiers);
        }
        PanelInputMsg::Focus { focused } => {
            out.push(5);
            out.push(u8::from(*focused));
        }
        PanelInputMsg::Resize { w, h } => {
            out.push(6);
            out.extend_from_slice(&w.to_le_bytes());
            out.extend_from_slice(&h.to_le_bytes());
        }
        PanelInputMsg::RestoreState { bytes } => {
            out.push(7);
            encode_bytes(bytes, out)?;
        }
    }
    Ok(())
}

fn encode_output(output: &PanelOutputMsg, out: &mut Vec<u8>) -> Result<(), ProtocolError> {
    match output {
        PanelOutputMsg::Draw(list) => {
            out.push(1);
            if list.commands.len() > MAX_DRAW_CMDS {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: list.commands.len(),
                    limit: MAX_DRAW_CMDS,
                });
            }
            out.extend_from_slice(&(list.commands.len() as u32).to_le_bytes());
            let mut clip_depth = 0usize;
            for cmd in &list.commands {
                match cmd {
                    DrawCmd::Rect { x, y, w, h, rgba } => {
                        out.push(1);
                        out.extend_from_slice(&x.to_le_bytes());
                        out.extend_from_slice(&y.to_le_bytes());
                        out.extend_from_slice(&w.to_le_bytes());
                        out.extend_from_slice(&h.to_le_bytes());
                        out.extend_from_slice(&rgba.to_le_bytes());
                    }
                    DrawCmd::Line { x0, y0, x1, y1, rgba } => {
                        out.push(2);
                        out.extend_from_slice(&x0.to_le_bytes());
                        out.extend_from_slice(&y0.to_le_bytes());
                        out.extend_from_slice(&x1.to_le_bytes());
                        out.extend_from_slice(&y1.to_le_bytes());
                        out.extend_from_slice(&rgba.to_le_bytes());
                    }
                    DrawCmd::Glyphs { x, y, rgba, cells } => {
                        out.push(3);
                        out.extend_from_slice(&x.to_le_bytes());
                        out.extend_from_slice(&y.to_le_bytes());
                        out.extend_from_slice(&rgba.to_le_bytes());
                        encode_bytes(cells, out)?;
                    }
                    DrawCmd::Image { x, y, w, h, rgba_bytes } => {
                        let expected = (*w as usize).saturating_mul(*h as usize).saturating_mul(4);
                        if rgba_bytes.len() != expected {
                            return Err(ProtocolError::ImageSizeMismatch {
                                expected,
                                actual: rgba_bytes.len(),
                            });
                        }
                        out.push(4);
                        out.extend_from_slice(&x.to_le_bytes());
                        out.extend_from_slice(&y.to_le_bytes());
                        out.extend_from_slice(&w.to_le_bytes());
                        out.extend_from_slice(&h.to_le_bytes());
                        encode_bytes(rgba_bytes, out)?;
                    }
                    DrawCmd::ClipPush { x, y, w, h } => {
                        clip_depth += 1;
                        if clip_depth > MAX_CLIP_DEPTH {
                            return Err(ProtocolError::ClipDepthExceeded);
                        }
                        out.push(5);
                        out.extend_from_slice(&x.to_le_bytes());
                        out.extend_from_slice(&y.to_le_bytes());
                        out.extend_from_slice(&w.to_le_bytes());
                        out.extend_from_slice(&h.to_le_bytes());
                    }
                    DrawCmd::ClipPop => {
                        if clip_depth == 0 {
                            return Err(ProtocolError::ClipDepthExceeded);
                        }
                        clip_depth -= 1;
                        out.push(6);
                    }
                }
            }
        }
        PanelOutputMsg::State(bytes) => {
            out.push(2);
            encode_bytes(bytes, out)?;
        }
        PanelOutputMsg::FocusPanel(id) => {
            out.push(3);
            out.extend_from_slice(&id.to_le_bytes());
        }
        PanelOutputMsg::SelectCoreId(id) => {
            out.push(4);
            out.extend_from_slice(&id.to_le_bytes());
        }
        PanelOutputMsg::ApplyEdits(edits) => {
            out.push(5);
            if edits.len() > MAX_CORE_EDITS {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: edits.len(),
                    limit: MAX_CORE_EDITS,
                });
            }
            out.extend_from_slice(&(edits.len() as u32).to_le_bytes());
            for edit in edits {
                match edit {
                    CoreEdit::SetProperty { object_id, key, value } => {
                        out.push(1);
                        out.extend_from_slice(&object_id.to_le_bytes());
                        encode_str(key, out)?;
                        match value {
                            CoreValue::Bool(b) => {
                                out.push(1);
                                out.push(u8::from(*b));
                            }
                            CoreValue::Int(i) => {
                                out.push(2);
                                out.extend_from_slice(&i.to_le_bytes());
                            }
                            CoreValue::Float(v) => {
                                out.push(3);
                                out.extend_from_slice(&v.to_le_bytes());
                            }
                            CoreValue::Text(s) => {
                                out.push(4);
                                encode_str(s, out)?;
                            }
                            CoreValue::Id(id) => {
                                out.push(5);
                                out.extend_from_slice(&id.to_le_bytes());
                            }
                        }
                    }
                    CoreEdit::SelectObject { object_id } => {
                        out.push(2);
                        out.extend_from_slice(&object_id.to_le_bytes());
                    }
                }
            }
        }
        PanelOutputMsg::Error(msg) => {
            out.push(6);
            encode_str(msg, out)?;
        }
    }
    Ok(())
}

fn encode_registration(reg: &Registration, out: &mut Vec<u8>) -> Result<(), ProtocolError> {
    encode_str(&reg.mode_id, out)?;
    encode_str(&reg.mode_name, out)?;
    encode_str(&reg.group, out)?;
    if reg.panel_kinds.len() > MAX_DRAW_CMDS || reg.tool_ids.len() > MAX_DRAW_CMDS {
        return Err(ProtocolError::LengthExceedsLimit {
            len: reg.panel_kinds.len().max(reg.tool_ids.len()),
            limit: MAX_DRAW_CMDS,
        });
    }
    out.extend_from_slice(&(reg.panel_kinds.len() as u32).to_le_bytes());
    for kind in &reg.panel_kinds {
        encode_str(kind, out)?;
    }
    out.extend_from_slice(&(reg.tool_ids.len() as u32).to_le_bytes());
    for tool in &reg.tool_ids {
        encode_str(tool, out)?;
    }
    Ok(())
}

fn decode_input(rd: &mut Reader<'_>) -> Result<PanelInputMsg, ProtocolError> {
    match rd.u8()? {
        1 => Ok(PanelInputMsg::MouseMove {
            x: rd.i32()?,
            y: rd.i32()?,
        }),
        2 => Ok(PanelInputMsg::MouseButton {
            button: rd.u8()?,
            down: rd.bool()?,
            x: rd.i32()?,
            y: rd.i32()?,
        }),
        3 => Ok(PanelInputMsg::Wheel {
            delta_x: rd.i32()?,
            delta_y: rd.i32()?,
            x: rd.i32()?,
            y: rd.i32()?,
        }),
        4 => Ok(PanelInputMsg::Key {
            code: rd.u32()?,
            down: rd.bool()?,
            modifiers: rd.u8()?,
        }),
        5 => Ok(PanelInputMsg::Focus {
            focused: rd.bool()?,
        }),
        6 => Ok(PanelInputMsg::Resize {
            w: rd.i32()?,
            h: rd.i32()?,
        }),
        7 => Ok(PanelInputMsg::RestoreState {
            bytes: rd.bytes()?,
        }),
        other => Err(ProtocolError::UnknownTag(other)),
    }
}

fn decode_output(rd: &mut Reader<'_>) -> Result<PanelOutputMsg, ProtocolError> {
    match rd.u8()? {
        1 => {
            let count = rd.u32()? as usize;
            if count > MAX_DRAW_CMDS {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: count,
                    limit: MAX_DRAW_CMDS,
                });
            }
            let mut commands = Vec::with_capacity(count.min(1024));
            let mut clip_depth = 0usize;
            for _ in 0..count {
                let cmd = match rd.u8()? {
                    1 => DrawCmd::Rect {
                        x: rd.i32()?,
                        y: rd.i32()?,
                        w: rd.i32()?,
                        h: rd.i32()?,
                        rgba: rd.u32()?,
                    },
                    2 => DrawCmd::Line {
                        x0: rd.i32()?,
                        y0: rd.i32()?,
                        x1: rd.i32()?,
                        y1: rd.i32()?,
                        rgba: rd.u32()?,
                    },
                    3 => DrawCmd::Glyphs {
                        x: rd.i32()?,
                        y: rd.i32()?,
                        rgba: rd.u32()?,
                        cells: rd.bytes()?,
                    },
                    4 => {
                        let x = rd.i32()?;
                        let y = rd.i32()?;
                        let w = rd.u32()?;
                        let h = rd.u32()?;
                        let rgba_bytes = rd.bytes()?;
                        let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
                        if rgba_bytes.len() != expected {
                            return Err(ProtocolError::ImageSizeMismatch {
                                expected,
                                actual: rgba_bytes.len(),
                            });
                        }
                        DrawCmd::Image {
                            x,
                            y,
                            w,
                            h,
                            rgba_bytes,
                        }
                    }
                    5 => {
                        clip_depth += 1;
                        if clip_depth > MAX_CLIP_DEPTH {
                            return Err(ProtocolError::ClipDepthExceeded);
                        }
                        DrawCmd::ClipPush {
                            x: rd.i32()?,
                            y: rd.i32()?,
                            w: rd.i32()?,
                            h: rd.i32()?,
                        }
                    }
                    6 => {
                        if clip_depth == 0 {
                            return Err(ProtocolError::ClipDepthExceeded);
                        }
                        clip_depth -= 1;
                        DrawCmd::ClipPop
                    }
                    other => return Err(ProtocolError::UnknownTag(other)),
                };
                commands.push(cmd);
            }
            Ok(PanelOutputMsg::Draw(DrawList { commands }))
        }
        2 => Ok(PanelOutputMsg::State(rd.bytes()?)),
        3 => Ok(PanelOutputMsg::FocusPanel(rd.u64()?)),
        4 => Ok(PanelOutputMsg::SelectCoreId(rd.u64()?)),
        5 => {
            let count = rd.u32()? as usize;
            if count > MAX_CORE_EDITS {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: count,
                    limit: MAX_CORE_EDITS,
                });
            }
            let mut edits = Vec::with_capacity(count.min(256));
            for _ in 0..count {
                let edit = match rd.u8()? {
                    1 => {
                        let object_id = rd.u64()?;
                        let key = rd.str()?;
                        let value = match rd.u8()? {
                            1 => CoreValue::Bool(rd.bool()?),
                            2 => CoreValue::Int(rd.i64()?),
                            3 => CoreValue::Float(rd.f64()?),
                            4 => CoreValue::Text(rd.str()?),
                            5 => CoreValue::Id(rd.u64()?),
                            other => return Err(ProtocolError::UnknownTag(other)),
                        };
                        CoreEdit::SetProperty {
                            object_id,
                            key,
                            value,
                        }
                    }
                    2 => CoreEdit::SelectObject {
                        object_id: rd.u64()?,
                    },
                    other => return Err(ProtocolError::UnknownTag(other)),
                };
                edits.push(edit);
            }
            Ok(PanelOutputMsg::ApplyEdits(edits))
        }
        6 => Ok(PanelOutputMsg::Error(rd.str()?)),
        other => Err(ProtocolError::UnknownTag(other)),
    }
}

fn decode_registration(rd: &mut Reader<'_>) -> Result<Registration, ProtocolError> {
    let mode_id = rd.str()?;
    let mode_name = rd.str()?;
    let group = rd.str()?;
    let pk_count = rd.u32()? as usize;
    if pk_count > MAX_DRAW_CMDS {
        return Err(ProtocolError::LengthExceedsLimit {
            len: pk_count,
            limit: MAX_DRAW_CMDS,
        });
    }
    let mut panel_kinds = Vec::with_capacity(pk_count.min(256));
    for _ in 0..pk_count {
        panel_kinds.push(rd.str()?);
    }
    let tool_count = rd.u32()? as usize;
    if tool_count > MAX_DRAW_CMDS {
        return Err(ProtocolError::LengthExceedsLimit {
            len: tool_count,
            limit: MAX_DRAW_CMDS,
        });
    }
    let mut tool_ids = Vec::with_capacity(tool_count.min(256));
    for _ in 0..tool_count {
        tool_ids.push(rd.str()?);
    }
    Ok(Registration {
        mode_id,
        mode_name,
        group,
        panel_kinds,
        tool_ids,
    })
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], ProtocolError> {
        if self.remaining() < n {
            return Err(ProtocolError::Truncated);
        }
        let slice = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, ProtocolError> {
        Ok(self.take(1)?[0])
    }

    fn bool(&mut self) -> Result<bool, ProtocolError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(ProtocolError::InvalidBoolean(other)),
        }
    }

    fn u32(&mut self) -> Result<u32, ProtocolError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i32(&mut self) -> Result<i32, ProtocolError> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, ProtocolError> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn i64(&mut self) -> Result<i64, ProtocolError> {
        let b = self.take(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn f64(&mut self) -> Result<f64, ProtocolError> {
        let b = self.take(8)?;
        Ok(f64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn bytes(&mut self) -> Result<Vec<u8>, ProtocolError> {
        let len = self.u32()? as usize;
        if len > MAX_MESSAGE_BYTES {
            return Err(ProtocolError::LengthExceedsLimit {
                len,
                limit: MAX_MESSAGE_BYTES,
            });
        }
        Ok(self.take(len)?.to_vec())
    }

    fn str(&mut self) -> Result<String, ProtocolError> {
        let len = self.u32()? as usize;
        if len > MAX_STRING_BYTES {
            return Err(ProtocolError::LengthExceedsLimit {
                len,
                limit: MAX_STRING_BYTES,
            });
        }
        let slice = self.take(len)?;
        std::str::from_utf8(slice)
            .map(str::to_string)
            .map_err(|_| ProtocolError::InvalidUtf8)
    }
}
