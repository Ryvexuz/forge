//! CMX 3600 EDL parsing, formatting, and atomic `NleTimeline` export/import.

use std::collections::BTreeMap;
use std::fmt;

use crate::timecode::{Timecode, TimecodeError, TimecodeRate};
use crate::timeline::{ClipId, EditError, NleTimeline, TrackId, TrackKind, TransitionKind};

/// Hard byte cap enforced before parsing or after formatting an EDL document.
pub const MAX_EDL_BYTES: usize = 4 * 1024 * 1024;
/// Hard event count cap per CMX 3600 (`001..=999`).
pub const MAX_EDL_EVENTS: usize = 999;

const MAX_TITLE_LEN: usize = 70;
const MAX_REEL_LEN: usize = 8;
const FORGE_DIP_TO_BLACK: &str = "DIP_TO_BLACK";

/// CMX 3600 track channel selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdlTrack {
    Video,
    Audio,
    AudioCh(u8),
    AudioBoth,
    AudioVideo,
}

impl EdlTrack {
    fn as_str(self) -> &'static str {
        match self {
            Self::Video => "V",
            Self::Audio => "A",
            Self::AudioCh(1) => "A1",
            Self::AudioCh(2) => "A2",
            Self::AudioCh(3) => "A3",
            Self::AudioCh(4) => "A4",
            Self::AudioCh(5) => "A5",
            Self::AudioCh(6) => "A6",
            Self::AudioCh(7) => "A7",
            Self::AudioCh(8) => "A8",
            Self::AudioCh(9) => "A9",
            Self::AudioCh(_) => "A?",
            Self::AudioBoth => "AA",
            Self::AudioVideo => "AA/V",
        }
    }

    fn parse(token: &str) -> Result<Self, EdlError> {
        match token {
            "V" => Ok(Self::Video),
            "A" => Ok(Self::Audio),
            "AA" => Ok(Self::AudioBoth),
            "AA/V" => Ok(Self::AudioVideo),
            s if s.len() == 2 && s.starts_with('A') => {
                let ch = s.as_bytes()[1];
                if (b'1'..=b'9').contains(&ch) {
                    Ok(Self::AudioCh(ch - b'0'))
                } else {
                    Err(EdlError::InvalidTrack(token.to_string()))
                }
            }
            _ => Err(EdlError::InvalidTrack(token.to_string())),
        }
    }

    fn to_timeline_track(self) -> Result<(String, TrackKind), EdlError> {
        match self {
            Self::Video => Ok(("V1".to_string(), TrackKind::Video)),
            Self::Audio => Ok(("A".to_string(), TrackKind::Audio)),
            Self::AudioCh(ch) if (1..=9).contains(&ch) => {
                Ok((format!("A{ch}"), TrackKind::Audio))
            }
            Self::AudioCh(ch) => Err(EdlError::InvalidTrack(format!("A{ch}"))),
            Self::AudioBoth => Ok(("AA".to_string(), TrackKind::Audio)),
            Self::AudioVideo => Ok(("AA/V".to_string(), TrackKind::Video)),
        }
    }

    fn from_timeline_track(name: &str, kind: TrackKind) -> Self {
        match kind {
            TrackKind::Video if name == "AA/V" => Self::AudioVideo,
            TrackKind::Video => Self::Video,
            TrackKind::Audio if name == "AA" => Self::AudioBoth,
            TrackKind::Audio if name == "A" => Self::Audio,
            TrackKind::Audio => {
                let bytes = name.as_bytes();
                if bytes.len() == 2 && bytes[0] == b'A' && (b'1'..=b'9').contains(&bytes[1]) {
                    Self::AudioCh(bytes[1] - b'0')
                } else {
                    Self::Audio
                }
            }
        }
    }
}

/// CMX 3600 edit transition type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdlEditType {
    Cut,
    Dissolve { frames: u32 },
    Wipe { code: u16, frames: u32 },
}

/// A single CMX 3600 edit event and its attached comment metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdlEvent {
    pub number: u16,
    pub reel: String,
    pub track: EdlTrack,
    pub edit_type: EdlEditType,
    pub src_in: Timecode,
    pub src_out: Timecode,
    pub rec_in: Timecode,
    pub rec_out: Timecode,
    pub from_clip_name: Option<String>,
    pub to_clip_name: Option<String>,
    pub dip_to_black: bool,
}

/// Parsed or constructed CMX 3600 EDL document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdlDocument {
    pub title: String,
    pub rate: TimecodeRate,
    pub events: Vec<EdlEvent>,
}

/// Errors returned by EDL parsing, formatting, export, or import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdlError {
    InputTooLarge { len: usize, cap: usize },
    TooManyEvents { count: usize, cap: usize },
    InvalidControlChar { line: usize, byte: u8 },
    InvalidTitle(String),
    FcmMismatch { expected_drop_frame: bool, found_drop_frame: bool },
    InvalidLine { line: usize, reason: String },
    InvalidEventNumber(u16),
    InvalidReel(String),
    InvalidTrack(String),
    InvalidEditType(String),
    Timecode(TimecodeError),
    RateMismatch,
    InvalidRange(&'static str),
    DurationMismatch { src_frames: u64, rec_frames: u64 },
    UnsupportedFeature(&'static str),
    UnalignedTicks,
    UnmappedReel(String),
    UnmappedAsset(u32),
    Timeline(EditError),
}

impl fmt::Display for EdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge { len, cap } => {
                write!(f, "EDL size {len} bytes exceeds limit {cap}")
            }
            Self::TooManyEvents { count, cap } => {
                write!(f, "EDL event count {count} exceeds limit {cap}")
            }
            Self::InvalidControlChar { line, byte } => {
                write!(f, "invalid control character 0x{byte:02x} on line {line}")
            }
            Self::InvalidTitle(msg) => write!(f, "invalid EDL title: {msg}"),
            Self::FcmMismatch {
                expected_drop_frame,
                found_drop_frame,
            } => write!(
                f,
                "EDL FCM mismatch: expected drop_frame={expected_drop_frame}, found {found_drop_frame}"
            ),
            Self::InvalidLine { line, reason } => write!(f, "invalid EDL line {line}: {reason}"),
            Self::InvalidEventNumber(n) => write!(f, "invalid EDL event number {n} (expected 1..=999)"),
            Self::InvalidReel(r) => write!(f, "invalid EDL reel '{r}'"),
            Self::InvalidTrack(t) => write!(f, "invalid EDL track '{t}'"),
            Self::InvalidEditType(e) => write!(f, "invalid EDL edit type '{e}'"),
            Self::Timecode(err) => write!(f, "EDL timecode error: {err}"),
            Self::RateMismatch => write!(f, "EDL timecode rate does not match document or timeline"),
            Self::InvalidRange(msg) => write!(f, "invalid EDL range: {msg}"),
            Self::DurationMismatch {
                src_frames,
                rec_frames,
            } => write!(
                f,
                "EDL duration mismatch: source {src_frames} frames vs record {rec_frames} frames"
            ),
            Self::UnsupportedFeature(feat) => write!(f, "unsupported EDL feature: {feat}"),
            Self::UnalignedTicks => write!(f, "timeline tick clock or clip ticks are not frame-aligned"),
            Self::UnmappedReel(reel) => write!(f, "no asset mapped for EDL reel '{reel}'"),
            Self::UnmappedAsset(id) => write!(f, "no EDL reel mapped for asset {id}"),
            Self::Timeline(err) => write!(f, "timeline edit error: {err}"),
        }
    }
}

impl std::error::Error for EdlError {}

impl From<TimecodeError> for EdlError {
    fn from(err: TimecodeError) -> Self {
        Self::Timecode(err)
    }
}

impl From<EditError> for EdlError {
    fn from(err: EditError) -> Self {
        Self::Timeline(err)
    }
}

/// Parses a CMX 3600 EDL string against the expected `TimecodeRate`.
pub fn parse_edl(text: &str, rate: TimecodeRate) -> Result<EdlDocument, EdlError> {
    if text.len() > MAX_EDL_BYTES {
        return Err(EdlError::InputTooLarge {
            len: text.len(),
            cap: MAX_EDL_BYTES,
        });
    }

    let mut title = String::new();
    let mut events: Vec<EdlEvent> = Vec::new();

    for (idx, raw_line) in text.split_inclusive('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw_line
            .strip_suffix("\r\n")
            .or_else(|| raw_line.strip_suffix('\n'))
            .unwrap_or(raw_line);
        for ch in line.chars() {
            if ch.is_control() {
                return Err(EdlError::InvalidControlChar {
                    line: line_no,
                    byte: u8::try_from(ch as u32).unwrap_or(0xff),
                });
            }
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("TITLE:") {
            let parsed = rest.trim();
            validate_title(parsed)?;
            title = parsed.to_string();
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("FCM:") {
            let found_df = match rest.trim() {
                "DROP FRAME" => true,
                "NON-DROP FRAME" => false,
                _ => {
                    return Err(EdlError::InvalidLine {
                        line: line_no,
                        reason: "expected DROP FRAME or NON-DROP FRAME".to_string(),
                    });
                }
            };
            let expected_df = rate.is_drop_frame();
            if found_df != expected_df {
                return Err(EdlError::FcmMismatch {
                    expected_drop_frame: expected_df,
                    found_drop_frame: found_df,
                });
            }
            continue;
        }
        if let Some(comment) = trimmed.strip_prefix('*') {
            if let Some(ev) = events.last_mut() {
                apply_comment(ev, comment.trim());
            }
            continue;
        }

        let parts: Vec<&str> = trimmed.split(' ').filter(|s| !s.is_empty()).collect();
        if parts[0] == "M2" {
            return Err(EdlError::UnsupportedFeature("M2 speed change"));
        }
        if events.len() >= MAX_EDL_EVENTS {
            return Err(EdlError::TooManyEvents {
                count: events.len() + 1,
                cap: MAX_EDL_EVENTS,
            });
        }
        events.push(parse_event_line(line_no, &parts, rate)?);
    }

    Ok(EdlDocument {
        title,
        rate,
        events,
    })
}

/// Formats an `EdlDocument` into canonical fixed-column CMX 3600 text.
pub fn format_edl(doc: &EdlDocument) -> Result<String, EdlError> {
    validate_title(&doc.title)?;
    if doc.events.len() > MAX_EDL_EVENTS {
        return Err(EdlError::TooManyEvents {
            count: doc.events.len(),
            cap: MAX_EDL_EVENTS,
        });
    }

    let mut out = String::new();
    let fcm = if doc.rate.is_drop_frame() {
        "DROP FRAME"
    } else {
        "NON-DROP FRAME"
    };
    out.push_str(&format!("TITLE: {}\nFCM: {fcm}\n", doc.title));

    for ev in &doc.events {
        if !(1..=MAX_EDL_EVENTS as u16).contains(&ev.number) {
            return Err(EdlError::InvalidEventNumber(ev.number));
        }
        validate_reel(&ev.reel)?;
        validate_event_ranges(ev.src_in, ev.src_out, ev.rec_in, ev.rec_out, doc.rate)?;
        if matches!(ev.track, EdlTrack::AudioCh(ch) if !(1..=9).contains(&ch)) {
            return Err(EdlError::InvalidTrack(ev.track.as_str().to_string()));
        }

        let track = ev.track.as_str();
        let line = match ev.edit_type {
            EdlEditType::Cut => format!(
                "{:03}  {:<8} {:<5} {:<4}     {} {} {} {}\n",
                ev.number, ev.reel, track, "C", ev.src_in, ev.src_out, ev.rec_in, ev.rec_out
            ),
            EdlEditType::Dissolve { frames } => {
                if frames == 0 {
                    return Err(EdlError::InvalidEditType("dissolve frames must be > 0".to_string()));
                }
                format!(
                    "{:03}  {:<8} {:<5} {:<4} {:03} {} {} {} {}\n",
                    ev.number,
                    ev.reel,
                    track,
                    "D",
                    frames,
                    ev.src_in,
                    ev.src_out,
                    ev.rec_in,
                    ev.rec_out
                )
            }
            EdlEditType::Wipe { code, frames } => {
                if frames == 0 || code > 999 {
                    return Err(EdlError::InvalidEditType(format!("W{code:03} {frames}")));
                }
                format!(
                    "{:03}  {:<8} {:<5} W{:03} {:03} {} {} {} {}\n",
                    ev.number,
                    ev.reel,
                    track,
                    code,
                    frames,
                    ev.src_in,
                    ev.src_out,
                    ev.rec_in,
                    ev.rec_out
                )
            }
        };
        out.push_str(&line);

        if let Some(name) = &ev.from_clip_name {
            validate_comment_text(name)?;
            out.push_str(&format!("* FROM CLIP NAME: {name}\n"));
        }
        if let Some(name) = &ev.to_clip_name {
            validate_comment_text(name)?;
            out.push_str(&format!("* TO CLIP NAME: {name}\n"));
        }
        if ev.dip_to_black {
            out.push_str(&format!("* FORGE_TRANSITION: {FORGE_DIP_TO_BLACK}\n"));
        }
    }

    if out.len() > MAX_EDL_BYTES {
        return Err(EdlError::InputTooLarge {
            len: out.len(),
            cap: MAX_EDL_BYTES,
        });
    }
    Ok(out)
}

/// Exports an `NleTimeline` into an `EdlDocument`, validating frame alignment and mapping transitions.
pub fn export_timeline_edl<F>(
    timeline: &NleTimeline,
    title: &str,
    rate: TimecodeRate,
    mut reel_for_asset: F,
) -> Result<EdlDocument, EdlError>
where
    F: FnMut(u32) -> Option<String>,
{
    validate_title(title)?;
    let state = timeline.state();
    if state.frame_ticks().is_none() {
        return Err(EdlError::UnalignedTicks);
    }
    if state.fps != u64::from(rate.nominal_fps()) {
        return Err(EdlError::RateMismatch);
    }
    if state.clips.len() > MAX_EDL_EVENTS {
        return Err(EdlError::TooManyEvents {
            count: state.clips.len(),
            cap: MAX_EDL_EVENTS,
        });
    }

    let mut clips: Vec<_> = state.clips.values().collect();
    clips.sort_by_key(|c| (c.start_tick, c.track_id, c.id));

    let mut events = Vec::with_capacity(clips.len());
    for (idx, clip) in clips.into_iter().enumerate() {
        let track_kind = state
            .track_kind(clip.track_id)
            .ok_or(EdlError::Timeline(EditError::MissingTrack(clip.track_id)))?;
        let track_name = state
            .tracks
            .get(&clip.track_id)
            .ok_or(EdlError::Timeline(EditError::MissingTrack(clip.track_id)))?;
        let reel = reel_for_asset(clip.asset_id).ok_or(EdlError::UnmappedAsset(clip.asset_id))?;
        validate_reel(&reel)?;

        let src_end = clip
            .source_in_tick
            .checked_add(clip.duration_ticks)
            .ok_or(EdlError::Timecode(TimecodeError::Overflow))?;
        let rec_end = clip
            .start_tick
            .checked_add(clip.duration_ticks)
            .ok_or(EdlError::Timecode(TimecodeError::Overflow))?;

        let src_in = Timecode::from_ticks(clip.source_in_tick, state.ticks_per_sec, state.fps, rate)?;
        let src_out = Timecode::from_ticks(src_end, state.ticks_per_sec, state.fps, rate)?;
        let rec_in = Timecode::from_ticks(clip.start_tick, state.ticks_per_sec, state.fps, rate)?;
        let rec_out = Timecode::from_ticks(rec_end, state.ticks_per_sec, state.fps, rate)?;
        validate_event_ranges(src_in, src_out, rec_in, rec_out, rate)?;

        let (edit_type, dip_to_black) = match timeline.transition(clip.id) {
            None => (EdlEditType::Cut, false),
            Some((TransitionKind::CrossDissolve, frames)) => (EdlEditType::Dissolve { frames }, false),
            Some((TransitionKind::HorizontalWipe, frames)) => {
                (EdlEditType::Wipe { code: 1, frames }, false)
            }
            Some((TransitionKind::DipToBlack, frames)) => (EdlEditType::Dissolve { frames }, true),
        };

        events.push(EdlEvent {
            number: (idx + 1) as u16,
            reel,
            track: EdlTrack::from_timeline_track(track_name, track_kind),
            edit_type,
            src_in,
            src_out,
            rec_in,
            rec_out,
            from_clip_name: None,
            to_clip_name: None,
            dip_to_black,
        });
    }

    Ok(EdlDocument {
        title: title.to_string(),
        rate,
        events,
    })
}

struct ResolvedEvent {
    track_name: String,
    track_kind: TrackKind,
    asset_id: u32,
    start_tick: u64,
    duration_ticks: u64,
    source_in_tick: u64,
    transition: Option<(TransitionKind, u32)>,
}

/// Atomically imports an `EdlDocument` into a fresh `NleTimeline`.
pub fn import_edl_into_timeline<F>(
    doc: &EdlDocument,
    ticks_per_sec: u64,
    max_tracks: usize,
    max_clips: usize,
    mut asset_for_reel: F,
) -> Result<NleTimeline, EdlError>
where
    F: FnMut(&str) -> Option<u32>,
{
    if doc.events.len() > MAX_EDL_EVENTS {
        return Err(EdlError::TooManyEvents {
            count: doc.events.len(),
            cap: MAX_EDL_EVENTS,
        });
    }

    let mut timeline = NleTimeline::new(
        ticks_per_sec,
        u64::from(doc.rate.nominal_fps()),
        max_tracks,
        max_clips,
    );
    let frame_ticks = timeline.state().frame_ticks().ok_or(EdlError::UnalignedTicks)?;

    let mut resolved = Vec::with_capacity(doc.events.len());
    for ev in &doc.events {
        validate_reel(&ev.reel)?;
        validate_event_ranges(ev.src_in, ev.src_out, ev.rec_in, ev.rec_out, doc.rate)?;
        let (track_name, track_kind) = ev.track.to_timeline_track()?;
        let asset_id = asset_for_reel(&ev.reel).ok_or_else(|| EdlError::UnmappedReel(ev.reel.clone()))?;

        let source_in_tick = ev.src_in.to_ticks(ticks_per_sec)?;
        let start_tick = ev.rec_in.to_ticks(ticks_per_sec)?;
        let end_tick = ev.rec_out.to_ticks(ticks_per_sec)?;
        let duration_ticks = end_tick
            .checked_sub(start_tick)
            .filter(|&d| d > 0)
            .ok_or(EdlError::InvalidRange("record duration must be positive"))?;

        let transition = match ev.edit_type {
            EdlEditType::Cut => {
                if ev.dip_to_black {
                    return Err(EdlError::InvalidRange("dip_to_black requires a dissolve edit"));
                }
                None
            }
            EdlEditType::Dissolve { frames } => {
                if frames == 0 {
                    return Err(EdlError::InvalidEditType("dissolve frames must be > 0".to_string()));
                }
                let kind = if ev.dip_to_black {
                    TransitionKind::DipToBlack
                } else {
                    TransitionKind::CrossDissolve
                };
                Some((kind, frames))
            }
            EdlEditType::Wipe { frames, .. } => {
                if frames == 0 {
                    return Err(EdlError::InvalidEditType("wipe frames must be > 0".to_string()));
                }
                if ev.dip_to_black {
                    return Err(EdlError::InvalidRange("dip_to_black requires a dissolve edit"));
                }
                Some((TransitionKind::HorizontalWipe, frames))
            }
        };

        resolved.push(ResolvedEvent {
            track_name,
            track_kind,
            asset_id,
            start_tick,
            duration_ticks,
            source_in_tick,
            transition,
        });
    }

    let mut handles = vec![0u64; resolved.len()];
    for (i, left) in resolved.iter().enumerate() {
        let Some(left_end) = left.start_tick.checked_add(left.duration_ticks) else {
            return Err(EdlError::Timecode(TimecodeError::Overflow));
        };
        for right in &resolved {
            if right.track_name == left.track_name
                && right.start_tick == left_end
                && let Some((_, frames)) = right.transition
            {
                let span = u64::from(frames)
                    .checked_mul(frame_ticks)
                    .ok_or(EdlError::Timecode(TimecodeError::Overflow))?;
                if span > handles[i] {
                    handles[i] = span;
                }
            }
        }
    }

    let mut track_ids: BTreeMap<String, TrackId> = BTreeMap::new();
    let mut transitions: Vec<(ClipId, TransitionKind, u32)> = Vec::new();
    for (item, handle) in resolved.into_iter().zip(handles) {
        let track_id = if let Some(&id) = track_ids.get(&item.track_name) {
            id
        } else {
            let id = timeline.add_track_kind(&item.track_name, item.track_kind)?;
            track_ids.insert(item.track_name, id);
            id
        };
        let source_total_ticks = item
            .source_in_tick
            .checked_add(item.duration_ticks)
            .and_then(|v| v.checked_add(handle))
            .ok_or(EdlError::Timecode(TimecodeError::Overflow))?;
        let clip_id = timeline.add_clip(
            track_id,
            item.asset_id,
            item.start_tick,
            item.duration_ticks,
            item.source_in_tick,
            source_total_ticks,
        )?;
        if let Some((kind, frames)) = item.transition {
            transitions.push((clip_id, kind, frames));
        }
    }

    for (clip_id, kind, frames) in transitions {
        timeline.set_transition(clip_id, frames, kind)?;
    }

    Ok(timeline)
}

fn parse_event_line(
    line_no: usize,
    parts: &[&str],
    rate: TimecodeRate,
) -> Result<EdlEvent, EdlError> {
    if parts.len() < 8 {
        return Err(EdlError::InvalidLine {
            line: line_no,
            reason: "too few fields in event line".to_string(),
        });
    }
    let number = parse_event_number(parts[0])?;
    validate_reel(parts[1])?;
    let track = EdlTrack::parse(parts[2])?;
    let (edit_type, tc_start) = match parts[3] {
        "C" => {
            if parts.len() != 8 {
                return Err(EdlError::InvalidLine {
                    line: line_no,
                    reason: "cut event expects 8 fields".to_string(),
                });
            }
            (EdlEditType::Cut, 4)
        }
        "D" => {
            if parts.len() != 9 {
                return Err(EdlError::InvalidLine {
                    line: line_no,
                    reason: "dissolve event expects 9 fields".to_string(),
                });
            }
            let frames = parse_frames(parts[4])?;
            (EdlEditType::Dissolve { frames }, 5)
        }
        tok if tok.len() == 4 && tok.starts_with('W') && tok[1..].bytes().all(|b| b.is_ascii_digit()) => {
            if parts.len() != 9 {
                return Err(EdlError::InvalidLine {
                    line: line_no,
                    reason: "wipe event expects 9 fields".to_string(),
                });
            }
            let code: u16 = tok[1..]
                .parse()
                .map_err(|_| EdlError::InvalidEditType(tok.to_string()))?;
            let frames = parse_frames(parts[4])?;
            (EdlEditType::Wipe { code, frames }, 5)
        }
        other => return Err(EdlError::InvalidEditType(other.to_string())),
    };

    let src_in = Timecode::parse(parts[tc_start], rate)?;
    let src_out = Timecode::parse(parts[tc_start + 1], rate)?;
    let rec_in = Timecode::parse(parts[tc_start + 2], rate)?;
    let rec_out = Timecode::parse(parts[tc_start + 3], rate)?;
    validate_event_ranges(src_in, src_out, rec_in, rec_out, rate)?;

    Ok(EdlEvent {
        number,
        reel: parts[1].to_string(),
        track,
        edit_type,
        src_in,
        src_out,
        rec_in,
        rec_out,
        from_clip_name: None,
        to_clip_name: None,
        dip_to_black: false,
    })
}

fn apply_comment(ev: &mut EdlEvent, comment: &str) {
    if let Some(val) = comment.strip_prefix("FROM CLIP NAME:") {
        let name = val.trim();
        if !name.is_empty() {
            ev.from_clip_name = Some(name.to_string());
        }
    } else if let Some(val) = comment.strip_prefix("TO CLIP NAME:") {
        let name = val.trim();
        if !name.is_empty() {
            ev.to_clip_name = Some(name.to_string());
        }
    } else if let Some(val) = comment.strip_prefix("FORGE_TRANSITION:")
        && val.trim() == FORGE_DIP_TO_BLACK
    {
        ev.dip_to_black = true;
    }
}

fn parse_event_number(tok: &str) -> Result<u16, EdlError> {
    if tok.len() != 3 || !tok.bytes().all(|b| b.is_ascii_digit()) {
        return Err(EdlError::InvalidEventNumber(0));
    }
    let n: u16 = tok.parse().map_err(|_| EdlError::InvalidEventNumber(0))?;
    if !(1..=MAX_EDL_EVENTS as u16).contains(&n) {
        return Err(EdlError::InvalidEventNumber(n));
    }
    Ok(n)
}

fn parse_frames(tok: &str) -> Result<u32, EdlError> {
    if tok.is_empty() || !tok.bytes().all(|b| b.is_ascii_digit()) {
        return Err(EdlError::InvalidEditType(tok.to_string()));
    }
    let frames: u32 = tok
        .parse()
        .map_err(|_| EdlError::InvalidEditType(tok.to_string()))?;
    if frames == 0 {
        return Err(EdlError::InvalidEditType("transition frames must be > 0".to_string()));
    }
    Ok(frames)
}

fn validate_title(title: &str) -> Result<(), EdlError> {
    if title.is_empty() || title.len() > MAX_TITLE_LEN {
        return Err(EdlError::InvalidTitle(format!(
            "length must be 1..={MAX_TITLE_LEN}"
        )));
    }
    if !title.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err(EdlError::InvalidTitle("must be printable ASCII".to_string()));
    }
    Ok(())
}

fn validate_reel(reel: &str) -> Result<(), EdlError> {
    if reel.is_empty() || reel.len() > MAX_REEL_LEN || !reel.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(EdlError::InvalidReel(reel.to_string()));
    }
    Ok(())
}

fn validate_comment_text(text: &str) -> Result<(), EdlError> {
    if !text.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err(EdlError::InvalidLine {
            line: 0,
            reason: "comment text must be printable ASCII".to_string(),
        });
    }
    Ok(())
}

fn validate_event_ranges(
    src_in: Timecode,
    src_out: Timecode,
    rec_in: Timecode,
    rec_out: Timecode,
    rate: TimecodeRate,
) -> Result<(), EdlError> {
    if src_in.rate != rate || src_out.rate != rate || rec_in.rate != rate || rec_out.rate != rate {
        return Err(EdlError::RateMismatch);
    }
    let si = src_in.to_frame_index()?;
    let so = src_out.to_frame_index()?;
    let ri = rec_in.to_frame_index()?;
    let ro = rec_out.to_frame_index()?;
    if so <= si {
        return Err(EdlError::InvalidRange("src_out must be > src_in"));
    }
    if ro <= ri {
        return Err(EdlError::InvalidRange("rec_out must be > rec_in"));
    }
    let src_frames = so - si;
    let rec_frames = ro - ri;
    if src_frames != rec_frames {
        return Err(EdlError::DurationMismatch {
            src_frames,
            rec_frames,
        });
    }
    Ok(())
}
