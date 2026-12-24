//! Persistent Media Workspace studio document (`BSMEDIA 1`).
//!
//! Captures and restores:
//! - Interactive Media clip list, selection, timeline length, and playhead
//!   (`workspace.interactive.media`), including `next_clip_id` continuity.
//! - Multi-track driver timeline (`timeline_view.timeline`, zoom, and scroll)
//!   via `timeline::format`.
//! - Files that clips are bound to (`crate::media_import`). The block is written
//!   only when there are any, so projects without footage are unchanged and
//!   older projects open as before. A missing file does not stop a project
//!   from opening. A relative path is relative to the project's folder. Studio
//!   writes one only for the copies a portable export put beside the project.
//! - Open streaming NLE [`crate::media_workspace::MediaWorkspace`] state
//!   (output config, lift/gamma/gain grade, display transform / LUT, and
//!   motion-graphics title overlay with embedded font faces).
//!
//! All parsing and reconstruction happen in [`prepare`] with strict fail-closed
//! validation and zero mutation of [`crate::DesktopStudioApp`]; [`install`] is
//! infallible.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use color::{
    ColorPipelineSpec,
    ocio::{Lut3D, OcioViewConfig, ViewTransform, WorkingSpace},
    ocio_lut::{BakedLut3D, LutDomain, MAX_BAKED_LUT3D_SIZE, MIN_BAKED_LUT3D_SIZE},
    ocio_native::TransformDirection,
};
use compositor::ColorWheelsGrade;
use foundation::sha256::Sha256Hasher;
use motion_graphics::{
    LayerContent, MotionComp, TrimMode, load_comp_reflect_text_with_fonts, save_comp_reflect_text,
};
use text::{font::FontFace, shape::TextDirection};
use timeline::{
    format as timeline_format,
    time::{TICKS_PER_SECOND, Time},
    track::{Interp, Timeline},
    view::TimelineView,
};
use vector2d::{
    path::{FillRule, PathCmd},
    stroke::{LineCap, LineJoin},
};

use crate::{
    DesktopStudioApp,
    media_import::{self, Footage, MAX_PATH_BYTES, MAX_SOURCE_IN_SEC, MediaAccess},
    media_workspace::{LiveMedia, LiveMediaSnapshot, MediaWorkspace, MediaWorkspaceConfig},
    studio_shell::{MediaClip, MediaStudioState},
};

/// Canonical key for Media Workspace inside `StudioSessionData::studio_docs`.
pub const DOC_KEY: &str = "media";

const FORMAT_HEADER: &str = "BSMEDIA 1";
const DEFAULT_TIMELINE_ZOOM: u64 = 20;

const MAX_PAYLOAD_BYTES: usize = 2 << 20;
const MAX_CLIPS: usize = 64;
const MAX_CLIP_NAME_BYTES: usize = 256;
const MAX_CLIP_TRACK: u8 = 15;
const MAX_TIMELINE_SEC: f32 = 86_400.0;
const MAX_TIMELINE_TICKS: i64 = 86_400 * TICKS_PER_SECOND;
const MAX_TIMELINE_ZOOM: u64 = 1_000_000;
const MAX_TIMELINE_BYTES: usize = 512 * 1024;
const MAX_TIMELINE_TRACKS: usize = 64;
const MAX_TIMELINE_CLIPS: usize = 512;
const MAX_TIMELINE_CHANNELS: usize = 256;
const MAX_TIMELINE_KEYS: usize = 4096;
const MAX_TIMELINE_TEXT_BYTES: usize = 256;

const MIN_WS_DIM: u32 = 32;
const MAX_WS_WIDTH: u32 = 4096;
const MAX_WS_HEIGHT: u32 = 2160;
const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;
const MAX_FPS: u32 = 240;
const MAX_WS_CACHE_BYTES: usize = 512 << 20;

const MAX_DISPLAY_STR_BYTES: usize = 256;
const MAX_TITLE_FONTS: usize = 16;
const MAX_FONT_BYTES: usize = 512 * 1024;
const MAX_TITLE_COMP_BYTES: usize = 512 * 1024;
const MAX_TITLE_DIM: usize = 4096;
/// Bound procedural audio buffer allocation across all audio clips when
/// reconstructing a live [`crate::media_workspace::MediaWorkspace`] (~64 MiB max).
const MAX_LIVE_AUDIO_SAMPLES: u64 = 8 * 1024 * 1024;

/// Fully validated Media Workspace state ready for infallible installation.
pub struct PreparedMediaWs {
    media: MediaStudioState,
    timeline: Timeline,
    timeline_zoom: u64,
    timeline_scroll: Time,
    footage: media_import::State,
    live_workspace: Option<Box<LiveMedia>>,
}

/// Returns `true` when the Media Studio holds authored edits beyond the fresh
/// startup defaults. Pure transport state (`playing`, `playhead_sec`) does not
/// by itself count as an authored document edit (`playhead_sec` is already
/// stored in the base session).
#[must_use]
pub fn is_authored(app: &DesktopStudioApp) -> bool {
    if app.media_workspace.is_some() {
        return true;
    }
    let media = &app.workspace.interactive.media;
    let default = MediaStudioState::default();
    if media.clips != default.clips
        || media.selected_clip_idx != default.selected_clip_idx
        || media.timeline_len_sec.to_bits() != default.timeline_len_sec.to_bits()
    {
        return true;
    }
    if !app.media_import.bindings(&media.clips).is_empty() {
        return true;
    }
    app.timeline_view.zoom() != DEFAULT_TIMELINE_ZOOM
        || app.timeline_view.scroll() != Time(0)
        || app.timeline_view.timeline != crate::build_studio_timeline()
}

/// Captures Media Workspace state into canonical `BSMEDIA 1` text.
///
/// Returns `Ok(None)` when the Media Studio is at its unedited default state.
pub fn capture(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    capture_to(app, None)
}

/// [`capture`] for a project that will be written to `destination`. A portable
/// copy beside it is stored by relative path, so the folder can move.
pub(super) fn capture_to(
    app: &DesktopStudioApp,
    destination: Option<&std::path::Path>,
) -> Result<Option<String>, String> {
    if !is_authored(app) {
        return Ok(None);
    }
    let text = encode_app(app, false)?;
    // A folder that does not exist yet holds no copies.
    let Some(folder) = destination
        .and_then(std::path::Path::parent)
        .and_then(|folder| folder.canonicalize().ok())
    else {
        return Ok(Some(text));
    };
    let index = app.artifact_index()?;
    rewrite_footage(
        &text,
        |path| match crate::project_docs::portable::sources::stored_form(&index, &folder, path) {
            Some(copy) => Ok(copy),
            None => media_import::storable_path(path).map(str::to_owned),
        },
    )
    .map(Some)
}

/// The same document with every clip's footage path replaced by `path`.
pub(super) fn rewrite_footage(
    payload: &str,
    path: impl Fn(&std::path::Path) -> Result<String, String>,
) -> Result<String, String> {
    let mut parsed = parse_document(payload)?;
    if parsed.bound.is_empty() {
        return Ok(payload.to_owned());
    }
    for footage in parsed.bound.values_mut() {
        footage.path = path(&footage.path)?.into();
    }
    let mut text = payload[..parsed.footage_block.start].to_owned();
    write_footage(&mut text, &parsed.bound)?;
    text.push_str(&payload[parsed.footage_block.end..]);
    if text.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "media document exceeds {} byte limit",
            MAX_PAYLOAD_BYTES
        ));
    }
    Ok(text)
}

/// Deterministic SHA-256 digest of authored Media Workspace content, ignoring
/// transient playhead position so scrubbing does not falsely mark a saved
/// project dirty. Streams fields directly into [`Sha256Hasher`] without full
/// payload serialization or cloning the live workspace. Returns `Ok(None)`
/// when unauthored.
pub fn dirty_digest(app: &DesktopStudioApp) -> Result<Option<[u8; 32]>, String> {
    if !is_authored(app) {
        return Ok(None);
    }
    let media = &app.workspace.interactive.media;
    validate_media_state(media)?;

    let timeline_zoom = app.timeline_view.zoom();
    if !(1..=MAX_TIMELINE_ZOOM).contains(&timeline_zoom) {
        return Err("media timeline_zoom out of range".into());
    }
    let timeline_scroll = app.timeline_view.scroll().0;
    if !(0..=MAX_TIMELINE_TICKS).contains(&timeline_scroll) {
        return Err("media timeline_scroll out of range".into());
    }
    validate_timeline(&app.timeline_view.timeline)?;

    let mut h = Sha256Hasher::new();
    h.update(b"BSMEDIA_DIGEST 1\0");

    let selected_clip_idx = if media.clips.is_empty() {
        0
    } else {
        media.selected_clip_idx
    };
    hash_u64(&mut h, selected_clip_idx as u64);
    // Transient `playhead_sec` and `playing` are intentionally excluded.
    hash_f32(&mut h, media.timeline_len_sec);
    hash_clips(&mut h, media);

    hash_u64(&mut h, timeline_zoom);
    hash_i64(&mut h, timeline_scroll);
    hash_timeline(&mut h, &app.timeline_view.timeline);

    let bound = app.media_import.bindings(&media.clips);
    hash_sources(&mut h, app, &bound)?;
    Ok(Some(h.finalize()))
}

/// Match the inputs of the live delivery bridge. Selection, zoom, scroll,
/// transport and the independent driver timeline affect project persistence
/// but are not inputs to a movie assembled from the Media Studio clips.
pub(crate) fn delivery_digest(
    app: &DesktopStudioApp,
    bound: &BTreeMap<u32, Footage>,
) -> Result<[u8; 32], String> {
    let mut h = Sha256Hasher::new();
    h.update(b"BSMEDIA_DELIVERY 1\0");
    hash_clips(&mut h, &app.workspace.interactive.media);
    hash_sources(&mut h, app, bound)?;
    Ok(h.finalize())
}

fn hash_clips(h: &mut Sha256Hasher, media: &MediaStudioState) {
    hash_u64(h, media.clips.len() as u64);
    for clip in &media.clips {
        hash_u32(h, clip.id);
        hash_u8(h, clip.track);
        hash_f32(h, clip.start_sec);
        hash_f32(h, clip.duration_sec);
        hash_f32(h, clip.gain_db);
        hash_str(h, &clip.name);
    }
}

fn hash_sources(
    h: &mut Sha256Hasher,
    app: &DesktopStudioApp,
    bound: &BTreeMap<u32, Footage>,
) -> Result<(), String> {
    hash_u64(h, bound.len() as u64);
    for (id, footage) in bound {
        hash_u32(h, *id);
        hash_f64(h, footage.source_in_sec);
        hash_str(h, media_import::storable_path(&footage.path)?);
    }

    if let Some(ws) = app.media_workspace() {
        hash_u8(h, 1);
        hash_live_workspace(h, &app.workspace.interactive.media, ws)?;
    } else {
        hash_u8(h, 0);
    }

    Ok(())
}

/// Reconstruct an interactive document. Missing media remains available
/// for relinking. Callers with restricted file access use [`prepare_with_check`].
pub fn prepare(payload: &str) -> Result<PreparedMediaWs, String> {
    reconstruct(parse_document(payload)?, MediaAccess::default())
}

/// [`prepare`] for a document read from a project in `project_dir`.
pub(super) fn prepare_in(
    payload: &str,
    project_dir: &std::path::Path,
) -> Result<PreparedMediaWs, String> {
    let mut parsed = parse_document(payload)?;
    // Only a project file has a folder of its own.
    if project_dir.is_absolute() {
        resolve_footage(&mut parsed, project_dir)?;
    }
    reconstruct(parsed, MediaAccess::default())
}

/// Resolve relative references once, against the actual project folder.
fn resolve_footage(
    parsed: &mut ParsedMediaWs,
    project_dir: &std::path::Path,
) -> Result<(), String> {
    for file in parsed.bound.values_mut() {
        if file.path.is_relative() {
            file.path = project_dir.join(&file.path);
            media_import::storable_path(&file.path)?;
        }
    }
    Ok(())
}

/// Reconstruct a document under the caller's file policy. Relative references
/// resolve against the project folder. The check runs for the complete set
/// before decoding and again at use, including on workers. A refusal aborts
/// preparation instead of substituting an offline clip.
pub fn prepare_with_check(
    payload: &str,
    project_dir: &std::path::Path,
    check: impl Fn(&std::path::Path) -> Result<(), String> + Send + Sync + 'static,
) -> Result<PreparedMediaWs, String> {
    if !project_dir.is_absolute() {
        return Err("An absolute project folder is required for bound footage".into());
    }
    let access = MediaAccess::new(check);
    let mut parsed = parse_document(payload)?;
    resolve_footage(&mut parsed, project_dir)?;
    for file in parsed.bound.values() {
        access.check(&file.path)?;
    }
    reconstruct(parsed, access)
}

fn reconstruct(parsed: ParsedMediaWs, access: MediaAccess) -> Result<PreparedMediaWs, String> {
    let live_workspace = parsed
        .snapshot
        .map(|snapshot| {
            LiveMedia::restore(&parsed.media, snapshot, &parsed.bound, &access).map(Box::new)
        })
        .transpose()?;
    Ok(PreparedMediaWs {
        footage: media_import::State::restored(&parsed.media.clips, parsed.bound, access),
        media: parsed.media,
        timeline: parsed.timeline,
        timeline_zoom: parsed.timeline_zoom,
        timeline_scroll: parsed.timeline_scroll,
        live_workspace,
    })
}

/// Parsing a recovery candidate must not start the decoder or read bound files.
pub(super) struct ParsedMediaWs {
    media: MediaStudioState,
    timeline: Timeline,
    timeline_zoom: u64,
    timeline_scroll: Time,
    bound: BTreeMap<u32, Footage>,
    /// Where the footage block, possibly empty, lies in the document.
    footage_block: std::ops::Range<usize>,
    snapshot: Option<LiveMediaSnapshot>,
}

/// Clip ids and footage paths a document refers to. Paths are not opened.
pub(super) fn footage_references(payload: &str) -> Result<Vec<(u32, std::path::PathBuf)>, String> {
    Ok(parse_document(payload)?
        .bound
        .into_iter()
        .map(|(id, footage)| (id, footage.path))
        .collect())
}

pub(super) fn parse_document(payload: &str) -> Result<ParsedMediaWs, String> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "media document exceeds {} byte limit",
            MAX_PAYLOAD_BYTES
        ));
    }

    let mut cursor = payload;
    let header = take_line(&mut cursor, "missing media document header")?;
    if header != FORMAT_HEADER {
        return Err(format!(
            "unsupported media document header '{header}' (expected '{FORMAT_HEADER}')"
        ));
    }

    let selected_clip_idx: usize = parse_kv_line(&mut cursor, "selected_clip_idx=")?;
    let playhead_sec = parse_finite_f32(take_kv(&mut cursor, "playhead_sec=")?, "playhead_sec")?;
    let timeline_len_sec = parse_finite_f32(
        take_kv(&mut cursor, "timeline_len_sec=")?,
        "timeline_len_sec",
    )?;
    if !(1.0..=MAX_TIMELINE_SEC).contains(&timeline_len_sec) {
        return Err("media timeline_len_sec out of range".into());
    }
    if !(0.0..=timeline_len_sec).contains(&playhead_sec) {
        return Err("media playhead_sec out of timeline range".into());
    }

    let clip_count: usize = parse_kv_line(&mut cursor, "clip_count=")?;
    if clip_count > MAX_CLIPS {
        return Err(format!(
            "media clip count {clip_count} exceeds limit {MAX_CLIPS}"
        ));
    }
    let mut clips = Vec::with_capacity(clip_count);
    let mut seen_ids = BTreeSet::new();
    for _ in 0..clip_count {
        let raw = take_kv(&mut cursor, "clip=")?;
        let clip = parse_clip(raw)?;
        if !seen_ids.insert(clip.id) {
            return Err(format!("duplicate media clip id {}", clip.id));
        }
        clips.push(clip);
    }

    if clips.is_empty() {
        if selected_clip_idx != 0 {
            return Err("selected_clip_idx must be 0 when clip list is empty".into());
        }
    } else if selected_clip_idx >= clips.len() {
        return Err("selected_clip_idx out of bounds".into());
    }

    let timeline_zoom: u64 = parse_kv_line(&mut cursor, "timeline_zoom=")?;
    if !(1..=MAX_TIMELINE_ZOOM).contains(&timeline_zoom) {
        return Err("media timeline_zoom out of range".into());
    }
    let timeline_scroll_ticks: i64 = parse_kv_line(&mut cursor, "timeline_scroll=")?;
    if !(0..=MAX_TIMELINE_TICKS).contains(&timeline_scroll_ticks) {
        return Err("media timeline_scroll out of range".into());
    }
    let timeline_scroll = Time(timeline_scroll_ticks);

    let timeline_bytes: usize = parse_kv_line(&mut cursor, "timeline_bytes=")?;
    if timeline_bytes == 0 || timeline_bytes > MAX_TIMELINE_BYTES {
        return Err("media timeline_bytes out of range".into());
    }
    let timeline_text = take_framed_bytes(&mut cursor, timeline_bytes, "timeline")?;
    let timeline = timeline_format::parse(timeline_text)
        .map_err(|e| format!("invalid media driver timeline: {e}"))?;
    validate_timeline(&timeline)?;
    // Verify view construction invariants up front so install is infallible.
    TimelineView::new(timeline.clone(), timeline_zoom, timeline_scroll, (1, 1))
        .map_err(|e| format!("invalid media timeline view parameters: {e:?}"))?;

    let media = build_media_studio_state(clips, selected_clip_idx, playhead_sec, timeline_len_sec);

    let block_start = payload.len() - cursor.len();
    let bound = parse_footage(&mut cursor, &seen_ids)?;
    let footage_block = block_start..payload.len() - cursor.len();
    let has_live = parse_bool_flag(take_kv(&mut cursor, "live_workspace=")?, "live_workspace")?;
    let snapshot = if has_live {
        let snapshot = parse_live_workspace(&mut cursor)?;
        validate_live_audio_budget(&media, snapshot.config)?;
        Some(snapshot)
    } else {
        None
    };

    let end = take_line(&mut cursor, "missing media document end marker")?;
    if end != "end" {
        return Err(format!("unexpected trailing media record '{end}'"));
    }
    if !cursor.is_empty() {
        return Err("trailing data after media document end marker".into());
    }

    Ok(ParsedMediaWs {
        media,
        timeline,
        timeline_zoom,
        timeline_scroll,
        bound,
        footage_block,
        snapshot,
    })
}

/// Infallibly installs validated Media Workspace state into `app`.
pub fn install(app: &mut DesktopStudioApp, prepared: PreparedMediaWs) {
    app.workspace.interactive.media = prepared.media;
    app.media_import = prepared.footage;
    *app.daw_io.sources.current() = app.export_sources();
    app.media_workspace = prepared.live_workspace;
    let size = app.timeline_view.size();
    app.timeline_view = TimelineView::new(
        prepared.timeline,
        prepared.timeline_zoom,
        prepared.timeline_scroll,
        size,
    )
    .expect("prepared media timeline view validated");
    app.timeline_undo.clear();
    app.media_history = Default::default();
    app.sync_timeline_playhead_from_media();
}

/// Resets Media Workspace state back to fresh defaults while preserving the
/// current playhead (used when opening a session without a `"media"` doc).
pub fn reset(app: &mut DesktopStudioApp) {
    let playhead = app.workspace.interactive.media.playhead_sec;
    let mut fresh = MediaStudioState::default();
    fresh.scrub_to(playhead);
    app.workspace.interactive.media = fresh;
    app.media_import = Default::default();
    *app.daw_io.sources.current() = app.export_sources();
    app.media_workspace = None;
    let size = app.timeline_view.size();
    app.timeline_view = TimelineView::new(
        crate::build_studio_timeline(),
        DEFAULT_TIMELINE_ZOOM,
        Time(0),
        size,
    )
    .expect("valid default studio timeline view");
    app.timeline_undo.clear();
    app.media_history = Default::default();
    app.sync_timeline_playhead_from_media();
}

// ---------------------------------------------------------------------------
// Streaming dirty digest

fn hash_u8(h: &mut Sha256Hasher, v: u8) {
    h.update(&[v]);
}

fn hash_u32(h: &mut Sha256Hasher, v: u32) {
    h.update(&v.to_le_bytes());
}

fn hash_u64(h: &mut Sha256Hasher, v: u64) {
    h.update(&v.to_le_bytes());
}

fn hash_i64(h: &mut Sha256Hasher, v: i64) {
    h.update(&v.to_le_bytes());
}

fn hash_f32(h: &mut Sha256Hasher, v: f32) {
    h.update(&clean_f32(v).to_bits().to_le_bytes());
}

fn hash_f64(h: &mut Sha256Hasher, v: f64) {
    h.update(&clean_f64(v).to_bits().to_le_bytes());
}

fn hash_bytes(h: &mut Sha256Hasher, bytes: &[u8]) {
    hash_u64(h, bytes.len() as u64);
    h.update(bytes);
}

fn hash_str(h: &mut Sha256Hasher, s: &str) {
    hash_bytes(h, s.as_bytes());
}

fn hash_opt_str(h: &mut Sha256Hasher, s: Option<&str>) {
    match s {
        None => hash_u8(h, 0),
        Some(v) => {
            hash_u8(h, 1);
            hash_str(h, v);
        }
    }
}

fn hash_opt_rgba(h: &mut Sha256Hasher, c: Option<[u8; 4]>) {
    match c {
        None => hash_u8(h, 0),
        Some(rgba) => {
            hash_u8(h, 1);
            h.update(&rgba);
        }
    }
}

fn hash_timeline(h: &mut Sha256Hasher, timeline: &Timeline) {
    hash_u64(h, timeline.tracks.len() as u64);
    for track in &timeline.tracks {
        hash_u64(h, track.id);
        hash_str(h, &track.kind);
        hash_str(h, &track.name);
        hash_u64(h, track.clips.len() as u64);
        for clip in &track.clips {
            hash_i64(h, clip.start.0);
            hash_i64(h, clip.len.0);
            hash_str(h, &clip.source);
            hash_i64(h, clip.source_offset.0);
            hash_str(h, &clip.name);
        }
        hash_u64(h, track.channels.len() as u64);
        for chan in &track.channels {
            hash_str(h, &chan.target);
            hash_u64(h, chan.keys.len() as u64);
            for key in &chan.keys {
                hash_i64(h, key.time.0);
                hash_f64(h, key.value);
                let interp_tag = match key.interp {
                    Interp::Step => 0,
                    Interp::Linear => 1,
                    Interp::Bezier => 2,
                    Interp::Hermite => 3,
                };
                hash_u8(h, interp_tag);
                match key.handles {
                    None => hash_u8(h, 0),
                    Some([(a, b), (c, d)]) => {
                        hash_u8(h, 1);
                        hash_f64(h, a);
                        hash_f64(h, b);
                        hash_f64(h, c);
                        hash_f64(h, d);
                    }
                }
            }
        }
    }
}

fn hash_live_workspace(
    h: &mut Sha256Hasher,
    media: &MediaStudioState,
    ws: &MediaWorkspace,
) -> Result<(), String> {
    let c = ws.config();
    validate_ws_config(c)?;
    validate_live_audio_budget(media, c)?;
    let g = ws.grade();
    validate_grade(g)?;
    let display = ws.display();
    display.validate().map_err(|e| e.to_string())?;

    hash_u32(h, c.width);
    hash_u32(h, c.height);
    hash_u32(h, c.fps);
    hash_u32(h, c.sample_rate);
    hash_u64(h, c.cache_bytes as u64);

    for v in g.lift {
        hash_f32(h, v);
    }
    for v in g.gamma {
        hash_f32(h, v);
    }
    for v in g.gain {
        hash_f32(h, v);
    }
    hash_f32(h, g.saturation);
    hash_f32(h, g.exposure_stops);

    hash_display(h, display)?;

    if let Some(comp) = ws.title_comp() {
        let start_sec = ws
            .title_start_sec()
            .ok_or("missing media title start_sec")?;
        if !start_sec.is_finite() || start_sec < 0.0 || start_sec > f64::from(MAX_TIMELINE_SEC) {
            return Err("media title start_sec out of range".into());
        }
        if !comp.duration.is_finite() || comp.duration <= 0.0 {
            return Err("media title duration out of range".into());
        }
        if comp.fonts().len() > MAX_TITLE_FONTS {
            return Err("media title font count exceeds limit".into());
        }
        hash_u8(h, 1);
        hash_f64(h, start_sec);
        hash_u64(h, comp.fonts().len() as u64);
        for font in comp.fonts() {
            let raw = font.raw_bytes();
            if raw.is_empty() || raw.len() > MAX_FONT_BYTES {
                return Err("media title font exceeds size limit".into());
            }
            hash_u32(h, font.face_index());
            hash_bytes(h, raw);
        }
        hash_motion_comp(h, comp);
    } else {
        hash_u8(h, 0);
    }
    Ok(())
}

fn hash_display(h: &mut Sha256Hasher, spec: &ColorPipelineSpec) -> Result<(), String> {
    match spec {
        ColorPipelineSpec::RustView(cfg) => {
            validate_display_str("config_id", &cfg.config_id)?;
            if !cfg.exposure_stops.is_finite() {
                return Err("non-finite display exposure_stops".into());
            }
            hash_u8(h, 0);
            let ws_tag = match cfg.working_space {
                WorkingSpace::LinearSrgb => 0,
                WorkingSpace::AcesCg => 1,
            };
            let view_tag = match cfg.view {
                ViewTransform::IdentityDisplaySrgb => 0,
                ViewTransform::KhronosPbrNeutral => 1,
                ViewTransform::AgxPunchy => 2,
            };
            hash_u8(h, ws_tag);
            hash_u8(h, view_tag);
            hash_f64(h, cfg.exposure_stops);
            hash_str(h, &cfg.config_id);
            match &cfg.look_lut {
                None => hash_u8(h, 0),
                Some(lut) => {
                    hash_u8(h, 1);
                    hash_cube_lut(h, lut)?;
                }
            }
        }
        ColorPipelineSpec::OcioNativeDisplayView {
            config_uri,
            src_colorspace,
            display,
            view,
            direction,
        } => {
            validate_display_str("config_uri", config_uri)?;
            validate_display_str("src_colorspace", src_colorspace)?;
            validate_display_str("display", display)?;
            validate_display_str("view", view)?;
            hash_u8(h, 1);
            let dir_tag = match direction {
                TransformDirection::Forward => 0,
                TransformDirection::Inverse => 1,
            };
            hash_u8(h, dir_tag);
            hash_str(h, config_uri);
            hash_str(h, src_colorspace);
            hash_str(h, display);
            hash_str(h, view);
        }
        ColorPipelineSpec::OcioNativeColorSpace {
            config_uri,
            src_colorspace,
            dst_colorspace,
        } => {
            validate_display_str("config_uri", config_uri)?;
            validate_display_str("src_colorspace", src_colorspace)?;
            validate_display_str("dst_colorspace", dst_colorspace)?;
            hash_u8(h, 2);
            hash_str(h, config_uri);
            hash_str(h, src_colorspace);
            hash_str(h, dst_colorspace);
        }
        ColorPipelineSpec::BakedLut3D { lut, tetrahedral } => {
            let expected_raw = expected_baked_lut_bytes(lut.size)?;
            if lut.data.len().checked_mul(16) != Some(expected_raw) {
                return Err("BakedLut3D entry count mismatch".into());
            }
            hash_u8(h, 3);
            hash_u32(h, lut.size);
            hash_u8(h, u8::from(*tetrahedral));
            match lut.domain {
                LutDomain::Linear { min, max } => {
                    hash_u8(h, 0);
                    for v in min {
                        hash_f32(h, v);
                    }
                    for v in max {
                        hash_f32(h, v);
                    }
                }
                LutDomain::Log2Shaper {
                    epsilon,
                    max_linear,
                } => {
                    hash_u8(h, 1);
                    hash_f32(h, epsilon);
                    hash_f32(h, max_linear);
                }
            }
            for px in &lut.data {
                for &v in px {
                    if !v.is_finite() {
                        return Err("non-finite BakedLut3D entry".into());
                    }
                    hash_f32(h, v);
                }
            }
        }
        ColorPipelineSpec::CubeLut3D(lut) => {
            hash_u8(h, 4);
            hash_cube_lut(h, lut)?;
        }
    }
    Ok(())
}

fn hash_cube_lut(h: &mut Sha256Hasher, lut: &Lut3D) -> Result<(), String> {
    let expected_raw = expected_cube_lut_bytes(lut.size)?;
    if lut.data.len().checked_mul(24) != Some(expected_raw) {
        return Err("Lut3D entry count mismatch".into());
    }
    hash_u64(h, lut.size as u64);
    for v in lut.domain_min {
        hash_f64(h, v);
    }
    for v in lut.domain_max {
        hash_f64(h, v);
    }
    for rgb in &lut.data {
        for &v in rgb {
            if !v.is_finite() {
                return Err("non-finite Lut3D entry".into());
            }
            hash_f64(h, v);
        }
    }
    Ok(())
}

fn hash_motion_comp(h: &mut Sha256Hasher, comp: &MotionComp) {
    hash_u64(h, comp.width as u64);
    hash_u64(h, comp.height as u64);
    hash_u64(h, comp.max_layers as u64);
    hash_u64(h, comp.max_expr_ops as u64);
    hash_f64(h, comp.duration);
    h.update(&comp.background());
    hash_u64(h, comp.layers.len() as u64);
    for layer in &comp.layers {
        hash_u64(h, layer.id as u64);
        match layer.parent {
            None => hash_u8(h, 0),
            Some(p) => {
                hash_u8(h, 1);
                hash_u64(h, p as u64);
            }
        }
        hash_f64(h, layer.transform.tx);
        hash_f64(h, layer.transform.ty);
        hash_f64(h, layer.transform.sx);
        hash_f64(h, layer.transform.sy);
        hash_f64(h, layer.transform.rot_rad);
        hash_opt_str(h, layer.tx_expr.as_deref());
        hash_opt_str(h, layer.ty_expr.as_deref());
        match &layer.content {
            LayerContent::RectShape {
                width,
                height,
                trim_start,
                trim_end,
                rgba,
            } => {
                hash_u8(h, 0);
                hash_f64(h, *width);
                hash_f64(h, *height);
                hash_f64(h, *trim_start);
                hash_f64(h, *trim_end);
                h.update(rgba);
            }
            LayerContent::TextAnimator {
                text,
                glyph_advance,
                glyph_size,
                stagger_per_glyph,
                anim_duration,
                lift_y,
                rgba,
            } => {
                hash_u8(h, 1);
                hash_str(h, text);
                hash_f64(h, *glyph_advance);
                hash_f64(h, *glyph_size);
                hash_f64(h, *stagger_per_glyph);
                hash_f64(h, *anim_duration);
                hash_f64(h, *lift_y);
                h.update(rgba);
            }
            LayerContent::VectorPath {
                path,
                trim,
                trim_start_expr,
                trim_end_expr,
                trim_offset_expr,
                fill_rgba,
                fill_rule,
                stroke_rgba,
                stroke_style,
                opacity,
            } => {
                hash_u8(h, 2);
                hash_u64(h, path.cmds.len() as u64);
                for cmd in &path.cmds {
                    match *cmd {
                        PathCmd::MoveTo { x, y } => {
                            hash_u8(h, 0);
                            hash_f32(h, x);
                            hash_f32(h, y);
                        }
                        PathCmd::LineTo { x, y } => {
                            hash_u8(h, 1);
                            hash_f32(h, x);
                            hash_f32(h, y);
                        }
                        PathCmd::QuadTo { cx, cy, x, y } => {
                            hash_u8(h, 2);
                            hash_f32(h, cx);
                            hash_f32(h, cy);
                            hash_f32(h, x);
                            hash_f32(h, y);
                        }
                        PathCmd::CubicTo {
                            c1x,
                            c1y,
                            c2x,
                            c2y,
                            x,
                            y,
                        } => {
                            hash_u8(h, 3);
                            hash_f32(h, c1x);
                            hash_f32(h, c1y);
                            hash_f32(h, c2x);
                            hash_f32(h, c2y);
                            hash_f32(h, x);
                            hash_f32(h, y);
                        }
                        PathCmd::ArcTo {
                            rx,
                            ry,
                            x_axis_rotation_deg,
                            large_arc,
                            sweep,
                            x,
                            y,
                        } => {
                            hash_u8(h, 4);
                            hash_f32(h, rx);
                            hash_f32(h, ry);
                            hash_f32(h, x_axis_rotation_deg);
                            hash_u8(h, u8::from(large_arc));
                            hash_u8(h, u8::from(sweep));
                            hash_f32(h, x);
                            hash_f32(h, y);
                        }
                        PathCmd::Close => hash_u8(h, 5),
                    }
                }
                hash_f64(h, trim.start);
                hash_f64(h, trim.end);
                hash_f64(h, trim.offset);
                hash_u8(
                    h,
                    match trim.mode {
                        TrimMode::Sequential => 0,
                        TrimMode::Simultaneous => 1,
                    },
                );
                hash_opt_str(h, trim_start_expr.as_deref());
                hash_opt_str(h, trim_end_expr.as_deref());
                hash_opt_str(h, trim_offset_expr.as_deref());
                hash_opt_rgba(h, *fill_rgba);
                hash_u8(
                    h,
                    match fill_rule {
                        FillRule::NonZero => 0,
                        FillRule::EvenOdd => 1,
                    },
                );
                hash_opt_rgba(h, *stroke_rgba);
                hash_f32(h, stroke_style.width);
                hash_u8(
                    h,
                    match stroke_style.cap {
                        LineCap::Butt => 0,
                        LineCap::Square => 1,
                        LineCap::Round => 2,
                    },
                );
                hash_u8(
                    h,
                    match stroke_style.join {
                        LineJoin::Miter => 0,
                        LineJoin::Bevel => 1,
                        LineJoin::Round => 2,
                    },
                );
                hash_f32(h, stroke_style.miter_limit);
                hash_f64(h, *opacity);
            }
            LayerContent::ShapedText { style, opacity } => {
                hash_u8(h, 3);
                hash_str(h, &style.text);
                hash_f64(h, style.font_size);
                hash_u8(h, u8::from(style.prefer_bold));
                hash_u8(h, u8::from(style.prefer_italic));
                match style.base_direction {
                    None => hash_u8(h, 0),
                    Some(TextDirection::Ltr) => hash_u8(h, 1),
                    Some(TextDirection::Rtl) => hash_u8(h, 2),
                }
                hash_opt_rgba(h, style.fill_rgba);
                hash_opt_rgba(h, style.stroke_rgba);
                hash_f64(h, style.stroke_width);
                hash_f64(h, *opacity);
                let a = &style.animator;
                hash_f64(h, a.stagger_per_glyph);
                hash_f64(h, a.anim_duration);
                hash_f64(h, a.start_time);
                hash_f64(h, a.ease.x1);
                hash_f64(h, a.ease.y1);
                hash_f64(h, a.ease.x2);
                hash_f64(h, a.ease.y2);
                hash_f64(h, a.offset_x);
                hash_f64(h, a.offset_y);
                hash_f64(h, a.start_scale_x);
                hash_f64(h, a.start_scale_y);
                hash_f64(h, a.start_rotation_rad);
                hash_f64(h, a.start_opacity);
                hash_f64(h, a.end_opacity);
                hash_f64(h, a.start_tracking);
                hash_f64(h, a.end_tracking);
                hash_f64(h, a.range_start);
                hash_f64(h, a.range_end);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Encoding

fn encode_app(app: &DesktopStudioApp, zero_playhead: bool) -> Result<String, String> {
    let media = &app.workspace.interactive.media;
    validate_media_state(media)?;

    let selected_clip_idx = if media.clips.is_empty() {
        0
    } else {
        media.selected_clip_idx
    };
    let playhead_sec = if zero_playhead {
        0.0
    } else {
        clean_f32(media.playhead_sec)
    };

    let timeline_zoom = app.timeline_view.zoom();
    if !(1..=MAX_TIMELINE_ZOOM).contains(&timeline_zoom) {
        return Err("media timeline_zoom out of range".into());
    }
    let timeline_scroll = app.timeline_view.scroll().0;
    if !(0..=MAX_TIMELINE_TICKS).contains(&timeline_scroll) {
        return Err("media timeline_scroll out of range".into());
    }
    validate_timeline(&app.timeline_view.timeline)?;
    let timeline_text = timeline_format::write(&app.timeline_view.timeline);
    if timeline_text.len() > MAX_TIMELINE_BYTES {
        return Err("media driver timeline exceeds size limit".into());
    }

    let mut out = String::with_capacity(512 + timeline_text.len());
    let _ = writeln!(out, "{FORMAT_HEADER}");
    let _ = writeln!(out, "selected_clip_idx={selected_clip_idx}");
    let _ = writeln!(out, "playhead_sec={playhead_sec}");
    let _ = writeln!(
        out,
        "timeline_len_sec={}",
        clean_f32(media.timeline_len_sec)
    );
    let _ = writeln!(out, "clip_count={}", media.clips.len());
    for clip in &media.clips {
        let _ = writeln!(
            out,
            "clip={} {} {} {} {} {}",
            clip.id,
            clip.track,
            clean_f32(clip.start_sec),
            clean_f32(clip.duration_sec),
            clean_f32(clip.gain_db),
            encode_hex_str(&clip.name),
        );
    }
    let _ = writeln!(out, "timeline_zoom={timeline_zoom}");
    let _ = writeln!(out, "timeline_scroll={timeline_scroll}");
    let _ = writeln!(out, "timeline_bytes={}", timeline_text.len());
    out.push_str(&timeline_text);
    out.push('\n');

    write_footage(&mut out, &app.media_import.bindings(&media.clips))?;

    if let Some(live) = app.media_workspace.as_deref() {
        let snapshot = live.snapshot_state();
        validate_live_audio_budget(media, snapshot.config)?;
        let _ = writeln!(out, "live_workspace=1");
        encode_live_workspace(&mut out, &snapshot)?;
    } else {
        let _ = writeln!(out, "live_workspace=0");
    }
    let _ = writeln!(out, "end");

    if out.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "media document exceeds {} byte limit",
            MAX_PAYLOAD_BYTES
        ));
    }
    Ok(out)
}

fn write_footage(out: &mut String, bound: &BTreeMap<u32, Footage>) -> Result<(), String> {
    if bound.is_empty() {
        return Ok(());
    }
    let _ = writeln!(out, "footage_count={}", bound.len());
    for (id, footage) in bound {
        let _ = writeln!(
            out,
            "footage={id} {} {}",
            clean_f64(footage.source_in_sec),
            encode_hex_str(media_import::storable_path(&footage.path)?),
        );
    }
    Ok(())
}

fn encode_live_workspace(out: &mut String, snapshot: &LiveMediaSnapshot) -> Result<(), String> {
    validate_ws_config(snapshot.config)?;
    validate_grade(snapshot.grade)?;
    snapshot.display.validate().map_err(|e| e.to_string())?;

    let c = snapshot.config;
    let _ = writeln!(
        out,
        "ws_config={} {} {} {} {}",
        c.width, c.height, c.fps, c.sample_rate, c.cache_bytes
    );

    let g = snapshot.grade;
    let _ = writeln!(
        out,
        "ws_grade={} {} {} {} {} {} {} {} {} {} {}",
        clean_f32(g.lift[0]),
        clean_f32(g.lift[1]),
        clean_f32(g.lift[2]),
        clean_f32(g.gamma[0]),
        clean_f32(g.gamma[1]),
        clean_f32(g.gamma[2]),
        clean_f32(g.gain[0]),
        clean_f32(g.gain[1]),
        clean_f32(g.gain[2]),
        clean_f32(g.saturation),
        clean_f32(g.exposure_stops),
    );

    encode_display(out, &snapshot.display)?;

    if let Some((comp, start_sec)) = &snapshot.title {
        if !start_sec.is_finite() || *start_sec < 0.0 || *start_sec > f64::from(MAX_TIMELINE_SEC) {
            return Err("media title start_sec out of range".into());
        }
        if !comp.duration.is_finite() || comp.duration <= 0.0 {
            return Err("media title duration out of range".into());
        }
        if comp.fonts().len() > MAX_TITLE_FONTS {
            return Err("media title font count exceeds limit".into());
        }
        let comp_text = save_comp_reflect_text(comp)
            .map_err(|e| format!("failed to serialize media title composition: {e}"))?;
        if comp_text.is_empty() || comp_text.len() > MAX_TITLE_COMP_BYTES {
            return Err("media title composition exceeds size limit".into());
        }
        let _ = writeln!(out, "ws_title=1");
        let _ = writeln!(out, "ws_title_start_sec={}", clean_f64(*start_sec));
        let _ = writeln!(out, "ws_title_fonts={}", comp.fonts().len());
        for font in comp.fonts() {
            let raw = font.raw_bytes();
            if raw.is_empty() || raw.len() > MAX_FONT_BYTES {
                return Err("media title font exceeds size limit".into());
            }
            let _ = writeln!(
                out,
                "ws_title_font={} {}",
                font.face_index(),
                encode_base64(raw)
            );
        }
        let _ = writeln!(out, "ws_title_comp_bytes={}", comp_text.len());
        out.push_str(&comp_text);
        out.push('\n');
    } else {
        let _ = writeln!(out, "ws_title=0");
    }
    Ok(())
}

fn encode_display(out: &mut String, spec: &ColorPipelineSpec) -> Result<(), String> {
    match spec {
        ColorPipelineSpec::RustView(cfg) => {
            validate_display_str("config_id", &cfg.config_id)?;
            if !cfg.exposure_stops.is_finite() {
                return Err("non-finite display exposure_stops".into());
            }
            let ws = match cfg.working_space {
                WorkingSpace::LinearSrgb => "linear_srgb",
                WorkingSpace::AcesCg => "aces_cg",
            };
            let view = match cfg.view {
                ViewTransform::IdentityDisplaySrgb => "identity_display_srgb",
                ViewTransform::KhronosPbrNeutral => "khronos_pbr_neutral",
                ViewTransform::AgxPunchy => "agx_punchy",
            };
            let _ = writeln!(
                out,
                "ws_display=rust_view {ws} {view} {} {} {}",
                clean_f64(cfg.exposure_stops),
                encode_hex_str(&cfg.config_id),
                u8::from(cfg.look_lut.is_some()),
            );
            if let Some(lut) = &cfg.look_lut {
                encode_cube_lut(out, lut)?;
            }
        }
        ColorPipelineSpec::OcioNativeDisplayView {
            config_uri,
            src_colorspace,
            display,
            view,
            direction,
        } => {
            validate_display_str("config_uri", config_uri)?;
            validate_display_str("src_colorspace", src_colorspace)?;
            validate_display_str("display", display)?;
            validate_display_str("view", view)?;
            let dir = match direction {
                TransformDirection::Forward => "forward",
                TransformDirection::Inverse => "inverse",
            };
            let _ = writeln!(
                out,
                "ws_display=ocio_display_view {dir} {} {} {} {}",
                encode_hex_str(config_uri),
                encode_hex_str(src_colorspace),
                encode_hex_str(display),
                encode_hex_str(view),
            );
        }
        ColorPipelineSpec::OcioNativeColorSpace {
            config_uri,
            src_colorspace,
            dst_colorspace,
        } => {
            validate_display_str("config_uri", config_uri)?;
            validate_display_str("src_colorspace", src_colorspace)?;
            validate_display_str("dst_colorspace", dst_colorspace)?;
            let _ = writeln!(
                out,
                "ws_display=ocio_colorspace {} {} {}",
                encode_hex_str(config_uri),
                encode_hex_str(src_colorspace),
                encode_hex_str(dst_colorspace),
            );
        }
        ColorPipelineSpec::BakedLut3D { lut, tetrahedral } => {
            let expected_raw = expected_baked_lut_bytes(lut.size)?;
            let mut raw = Vec::with_capacity(expected_raw);
            for px in &lut.data {
                for &v in px {
                    if !v.is_finite() {
                        return Err("non-finite BakedLut3D entry".into());
                    }
                    raw.extend_from_slice(&clean_f32(v).to_le_bytes());
                }
            }
            if raw.len() != expected_raw {
                return Err("BakedLut3D entry count mismatch".into());
            }
            let domain = match lut.domain {
                LutDomain::Linear { min, max } => format!(
                    "linear {} {} {} {} {} {}",
                    clean_f32(min[0]),
                    clean_f32(min[1]),
                    clean_f32(min[2]),
                    clean_f32(max[0]),
                    clean_f32(max[1]),
                    clean_f32(max[2]),
                ),
                LutDomain::Log2Shaper {
                    epsilon,
                    max_linear,
                } => format!("log2 {} {}", clean_f32(epsilon), clean_f32(max_linear)),
            };
            let _ = writeln!(
                out,
                "ws_display=baked_lut3d {} {} {domain} {}",
                lut.size,
                u8::from(*tetrahedral),
                encode_base64(&raw),
            );
        }
        ColorPipelineSpec::CubeLut3D(lut) => {
            let _ = writeln!(out, "ws_display=cube_lut3d");
            encode_cube_lut(out, lut)?;
        }
    }
    Ok(())
}

fn encode_cube_lut(out: &mut String, lut: &Lut3D) -> Result<(), String> {
    let expected_raw = expected_cube_lut_bytes(lut.size)?;
    let mut raw = Vec::with_capacity(expected_raw);
    for rgb in &lut.data {
        for &v in rgb {
            if !v.is_finite() {
                return Err("non-finite Lut3D entry".into());
            }
            raw.extend_from_slice(&clean_f64(v).to_le_bytes());
        }
    }
    if raw.len() != expected_raw {
        return Err("Lut3D entry count mismatch".into());
    }
    let _ = writeln!(
        out,
        "ws_cube_lut={} {} {} {} {} {} {} {}",
        lut.size,
        clean_f64(lut.domain_min[0]),
        clean_f64(lut.domain_min[1]),
        clean_f64(lut.domain_min[2]),
        clean_f64(lut.domain_max[0]),
        clean_f64(lut.domain_max[1]),
        clean_f64(lut.domain_max[2]),
        encode_base64(&raw),
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Parsing & Validation

fn parse_clip(raw: &str) -> Result<MediaClip, String> {
    let parts: Vec<&str> = raw.split(' ').collect();
    if parts.len() != 6 {
        return Err("malformed media clip record".into());
    }
    let id: u32 = parts[0].parse().map_err(|_| "invalid media clip id")?;
    if id == 0 {
        return Err("media clip id must be >= 1".into());
    }
    let track: u8 = parts[1].parse().map_err(|_| "invalid media clip track")?;
    if track > MAX_CLIP_TRACK {
        return Err("media clip track out of range".into());
    }
    let start_sec = parse_finite_f32(parts[2], "clip start_sec")?;
    let duration_sec = parse_finite_f32(parts[3], "clip duration_sec")?;
    let gain_db = parse_finite_f32(parts[4], "clip gain_db")?;
    let name = decode_hex_str(parts[5], MAX_CLIP_NAME_BYTES, "clip name")?;
    let clip = MediaClip {
        id,
        name,
        track,
        start_sec,
        duration_sec,
        gain_db,
    };
    validate_clip(&clip)?;
    Ok(clip)
}

/// The optional footage block. Paths are not opened here.
fn parse_footage(
    cursor: &mut &str,
    clip_ids: &BTreeSet<u32>,
) -> Result<BTreeMap<u32, Footage>, String> {
    let mut bound = BTreeMap::new();
    if !cursor.starts_with("footage_count=") {
        return Ok(bound);
    }
    let count: usize = parse_kv_line(cursor, "footage_count=")?;
    if count == 0 || count > clip_ids.len() {
        return Err("media footage_count out of range".into());
    }
    for _ in 0..count {
        let raw = take_kv(cursor, "footage=")?;
        let parts: Vec<&str> = raw.split(' ').collect();
        let [id, source_in, path] = parts[..] else {
            return Err("malformed media footage record".into());
        };
        let id: u32 = id.parse().map_err(|_| "invalid media footage clip id")?;
        if !clip_ids.contains(&id) {
            return Err(format!("media footage names unknown clip {id}"));
        }
        let source_in_sec = parse_finite_f64(source_in, "footage source_in_sec")?;
        if !(0.0..=MAX_SOURCE_IN_SEC).contains(&source_in_sec) {
            return Err("media footage source_in_sec out of range".into());
        }
        let path = decode_hex_str(path, MAX_PATH_BYTES, "footage path")?;
        media_import::storable_path(path.as_ref())?;
        let footage = Footage {
            path: path.into(),
            source_in_sec,
        };
        if bound.insert(id, footage).is_some() {
            return Err(format!("duplicate media footage for clip {id}"));
        }
    }
    Ok(bound)
}

fn parse_live_workspace(cursor: &mut &str) -> Result<LiveMediaSnapshot, String> {
    let cfg_raw = take_kv(cursor, "ws_config=")?;
    let cfg_parts: Vec<&str> = cfg_raw.split(' ').collect();
    if cfg_parts.len() != 5 {
        return Err("malformed ws_config record".into());
    }
    let config = MediaWorkspaceConfig {
        width: cfg_parts[0].parse().map_err(|_| "invalid ws width")?,
        height: cfg_parts[1].parse().map_err(|_| "invalid ws height")?,
        fps: cfg_parts[2].parse().map_err(|_| "invalid ws fps")?,
        sample_rate: cfg_parts[3].parse().map_err(|_| "invalid ws sample_rate")?,
        cache_bytes: cfg_parts[4].parse().map_err(|_| "invalid ws cache_bytes")?,
    };
    validate_ws_config(config)?;

    let grade_raw = take_kv(cursor, "ws_grade=")?;
    let g_parts: Vec<&str> = grade_raw.split(' ').collect();
    if g_parts.len() != 11 {
        return Err("malformed ws_grade record".into());
    }
    let grade = ColorWheelsGrade {
        lift: [
            parse_finite_f32(g_parts[0], "grade lift[0]")?,
            parse_finite_f32(g_parts[1], "grade lift[1]")?,
            parse_finite_f32(g_parts[2], "grade lift[2]")?,
        ],
        gamma: [
            parse_finite_f32(g_parts[3], "grade gamma[0]")?,
            parse_finite_f32(g_parts[4], "grade gamma[1]")?,
            parse_finite_f32(g_parts[5], "grade gamma[2]")?,
        ],
        gain: [
            parse_finite_f32(g_parts[6], "grade gain[0]")?,
            parse_finite_f32(g_parts[7], "grade gain[1]")?,
            parse_finite_f32(g_parts[8], "grade gain[2]")?,
        ],
        saturation: parse_finite_f32(g_parts[9], "grade saturation")?,
        exposure_stops: parse_finite_f32(g_parts[10], "grade exposure_stops")?,
    };
    validate_grade(grade)?;

    let display = parse_display(cursor)?;
    display.validate().map_err(|e| e.to_string())?;

    let has_title = parse_bool_flag(take_kv(cursor, "ws_title=")?, "ws_title")?;
    let title = if has_title {
        let start_sec = parse_finite_f64(
            take_kv(cursor, "ws_title_start_sec=")?,
            "ws_title_start_sec",
        )?;
        if !(0.0..=f64::from(MAX_TIMELINE_SEC)).contains(&start_sec) {
            return Err("ws_title_start_sec out of range".into());
        }
        let font_count: usize = parse_kv_line(cursor, "ws_title_fonts=")?;
        if font_count > MAX_TITLE_FONTS {
            return Err(format!(
                "ws_title_fonts {font_count} exceeds limit {MAX_TITLE_FONTS}"
            ));
        }
        let mut fonts = Vec::with_capacity(font_count);
        for _ in 0..font_count {
            let font_raw = take_kv(cursor, "ws_title_font=")?;
            let (idx_s, b64) = font_raw
                .split_once(' ')
                .ok_or("malformed ws_title_font record")?;
            let face_index: u32 = idx_s.parse().map_err(|_| "invalid font face_index")?;
            let bytes = decode_base64(b64, MAX_FONT_BYTES)?;
            if bytes.is_empty() {
                return Err("empty media title font data".into());
            }
            let face = FontFace::from_bytes(bytes, face_index)
                .map_err(|e| format!("invalid media title font: {e}"))?;
            fonts.push(face);
        }
        let comp_bytes: usize = parse_kv_line(cursor, "ws_title_comp_bytes=")?;
        if comp_bytes == 0 || comp_bytes > MAX_TITLE_COMP_BYTES {
            return Err("ws_title_comp_bytes out of range".into());
        }
        let comp_text = take_framed_bytes(cursor, comp_bytes, "title composition")?;
        let comp: MotionComp = load_comp_reflect_text_with_fonts(comp_text, MAX_TITLE_DIM, fonts)
            .map_err(|e| format!("invalid media title composition: {e}"))?;
        Some((comp, start_sec))
    } else {
        None
    };

    Ok(LiveMediaSnapshot {
        config,
        grade,
        display,
        title,
    })
}

fn parse_display(cursor: &mut &str) -> Result<ColorPipelineSpec, String> {
    let raw = take_kv(cursor, "ws_display=")?;
    let parts: Vec<&str> = raw.split(' ').collect();
    match parts.first().copied() {
        Some("rust_view") => {
            if parts.len() != 6 {
                return Err("malformed rust_view display record".into());
            }
            let working_space = match parts[1] {
                "linear_srgb" => WorkingSpace::LinearSrgb,
                "aces_cg" => WorkingSpace::AcesCg,
                _ => return Err("unknown display working_space".into()),
            };
            let view = match parts[2] {
                "identity_display_srgb" => ViewTransform::IdentityDisplaySrgb,
                "khronos_pbr_neutral" => ViewTransform::KhronosPbrNeutral,
                "agx_punchy" => ViewTransform::AgxPunchy,
                _ => return Err("unknown display view transform".into()),
            };
            let exposure_stops = parse_finite_f64(parts[3], "display exposure_stops")?;
            let config_id = decode_hex_str(parts[4], MAX_DISPLAY_STR_BYTES, "config_id")?;
            validate_display_str("config_id", &config_id)?;
            let has_lut = parse_bool_flag(parts[5], "rust_view has_lut")?;
            let look_lut = if has_lut {
                Some(parse_cube_lut(cursor)?)
            } else {
                None
            };
            Ok(ColorPipelineSpec::RustView(OcioViewConfig {
                config_id,
                working_space,
                view,
                exposure_stops,
                look_lut,
            }))
        }
        Some("ocio_display_view") => {
            if parts.len() != 6 {
                return Err("malformed ocio_display_view record".into());
            }
            let direction = match parts[1] {
                "forward" => TransformDirection::Forward,
                "inverse" => TransformDirection::Inverse,
                _ => return Err("unknown OCIO transform direction".into()),
            };
            let config_uri = decode_hex_str(parts[2], MAX_DISPLAY_STR_BYTES, "config_uri")?;
            let src_colorspace = decode_hex_str(parts[3], MAX_DISPLAY_STR_BYTES, "src_colorspace")?;
            let display = decode_hex_str(parts[4], MAX_DISPLAY_STR_BYTES, "display")?;
            let view = decode_hex_str(parts[5], MAX_DISPLAY_STR_BYTES, "view")?;
            validate_display_str("config_uri", &config_uri)?;
            validate_display_str("src_colorspace", &src_colorspace)?;
            validate_display_str("display", &display)?;
            validate_display_str("view", &view)?;
            Ok(ColorPipelineSpec::OcioNativeDisplayView {
                config_uri,
                src_colorspace,
                display,
                view,
                direction,
            })
        }
        Some("ocio_colorspace") => {
            if parts.len() != 4 {
                return Err("malformed ocio_colorspace record".into());
            }
            let config_uri = decode_hex_str(parts[1], MAX_DISPLAY_STR_BYTES, "config_uri")?;
            let src_colorspace = decode_hex_str(parts[2], MAX_DISPLAY_STR_BYTES, "src_colorspace")?;
            let dst_colorspace = decode_hex_str(parts[3], MAX_DISPLAY_STR_BYTES, "dst_colorspace")?;
            validate_display_str("config_uri", &config_uri)?;
            validate_display_str("src_colorspace", &src_colorspace)?;
            validate_display_str("dst_colorspace", &dst_colorspace)?;
            Ok(ColorPipelineSpec::OcioNativeColorSpace {
                config_uri,
                src_colorspace,
                dst_colorspace,
            })
        }
        Some("baked_lut3d") => {
            if parts.len() < 5 {
                return Err("malformed baked_lut3d record".into());
            }
            let size: u32 = parts[1].parse().map_err(|_| "invalid baked_lut3d size")?;
            let tetrahedral = parse_bool_flag(parts[2], "baked_lut3d tetrahedral")?;
            let (domain, b64) = match parts[3] {
                "linear" => {
                    if parts.len() != 11 {
                        return Err("malformed baked_lut3d linear domain".into());
                    }
                    let min = [
                        parse_finite_f32(parts[4], "lut min[0]")?,
                        parse_finite_f32(parts[5], "lut min[1]")?,
                        parse_finite_f32(parts[6], "lut min[2]")?,
                    ];
                    let max = [
                        parse_finite_f32(parts[7], "lut max[0]")?,
                        parse_finite_f32(parts[8], "lut max[1]")?,
                        parse_finite_f32(parts[9], "lut max[2]")?,
                    ];
                    (LutDomain::Linear { min, max }, parts[10])
                }
                "log2" => {
                    if parts.len() != 7 {
                        return Err("malformed baked_lut3d log2 domain".into());
                    }
                    let epsilon = parse_finite_f32(parts[4], "lut epsilon")?;
                    let max_linear = parse_finite_f32(parts[5], "lut max_linear")?;
                    (
                        LutDomain::Log2Shaper {
                            epsilon,
                            max_linear,
                        },
                        parts[6],
                    )
                }
                _ => return Err("unknown baked_lut3d domain".into()),
            };
            domain.validate().map_err(|e| e.to_string())?;
            let expected_raw = expected_baked_lut_bytes(size)?;
            let raw = decode_base64(b64, expected_raw)?;
            if raw.len() != expected_raw {
                return Err("baked_lut3d byte length mismatch".into());
            }
            let mut data = Vec::with_capacity(raw.len() / 16);
            for chunk in raw.as_chunks::<16>().0 {
                let mut px = [0.0f32; 4];
                for (i, slot) in px.iter_mut().enumerate() {
                    let v = f32::from_le_bytes([
                        chunk[i * 4],
                        chunk[i * 4 + 1],
                        chunk[i * 4 + 2],
                        chunk[i * 4 + 3],
                    ]);
                    if !v.is_finite() {
                        return Err("non-finite value in baked_lut3d".into());
                    }
                    *slot = v;
                }
                data.push(px);
            }
            Ok(ColorPipelineSpec::BakedLut3D {
                lut: BakedLut3D { size, domain, data },
                tetrahedral,
            })
        }
        Some("cube_lut3d") => {
            if parts.len() != 1 {
                return Err("malformed cube_lut3d record".into());
            }
            Ok(ColorPipelineSpec::CubeLut3D(parse_cube_lut(cursor)?))
        }
        _ => Err("unknown ws_display pipeline kind".into()),
    }
}

fn parse_cube_lut(cursor: &mut &str) -> Result<Lut3D, String> {
    let raw = take_kv(cursor, "ws_cube_lut=")?;
    let parts: Vec<&str> = raw.split(' ').collect();
    if parts.len() != 8 {
        return Err("malformed ws_cube_lut record".into());
    }
    let size: usize = parts[0].parse().map_err(|_| "invalid ws_cube_lut size")?;
    let expected_raw = expected_cube_lut_bytes(size)?;
    let domain_min = [
        parse_finite_f64(parts[1], "lut domain_min[0]")?,
        parse_finite_f64(parts[2], "lut domain_min[1]")?,
        parse_finite_f64(parts[3], "lut domain_min[2]")?,
    ];
    let domain_max = [
        parse_finite_f64(parts[4], "lut domain_max[0]")?,
        parse_finite_f64(parts[5], "lut domain_max[1]")?,
        parse_finite_f64(parts[6], "lut domain_max[2]")?,
    ];
    for c in 0..3 {
        if domain_max[c] <= domain_min[c] {
            return Err("ws_cube_lut domain_max must exceed domain_min".into());
        }
    }
    let raw_bytes = decode_base64(parts[7], expected_raw)?;
    if raw_bytes.len() != expected_raw {
        return Err("ws_cube_lut byte length mismatch".into());
    }
    let mut data = Vec::with_capacity(raw_bytes.len() / 24);
    for chunk in raw_bytes.as_chunks::<24>().0 {
        let mut rgb = [0.0f64; 3];
        for (i, slot) in rgb.iter_mut().enumerate() {
            let off = i * 8;
            let v = f64::from_le_bytes([
                chunk[off],
                chunk[off + 1],
                chunk[off + 2],
                chunk[off + 3],
                chunk[off + 4],
                chunk[off + 5],
                chunk[off + 6],
                chunk[off + 7],
            ]);
            if !v.is_finite() {
                return Err("non-finite value in ws_cube_lut".into());
            }
            *slot = v;
        }
        data.push(rgb);
    }
    Ok(Lut3D {
        size,
        domain_min,
        domain_max,
        data,
    })
}

// ---------------------------------------------------------------------------
// Validation helpers

fn validate_media_state(media: &MediaStudioState) -> Result<(), String> {
    if !media.timeline_len_sec.is_finite()
        || !(1.0..=MAX_TIMELINE_SEC).contains(&media.timeline_len_sec)
    {
        return Err("media timeline_len_sec out of range".into());
    }
    if !media.playhead_sec.is_finite()
        || !(0.0..=media.timeline_len_sec).contains(&media.playhead_sec)
    {
        return Err("media playhead_sec out of timeline range".into());
    }
    if media.clips.len() > MAX_CLIPS {
        return Err(format!(
            "media clip count {} exceeds limit {MAX_CLIPS}",
            media.clips.len()
        ));
    }
    if !media.clips.is_empty() && media.selected_clip_idx >= media.clips.len() {
        return Err("media selected_clip_idx out of bounds".into());
    }
    let mut ids = BTreeSet::new();
    for clip in &media.clips {
        validate_clip(clip)?;
        if !ids.insert(clip.id) {
            return Err(format!("duplicate media clip id {}", clip.id));
        }
    }
    Ok(())
}

fn validate_clip(clip: &MediaClip) -> Result<(), String> {
    if clip.id == 0 {
        return Err("media clip id must be >= 1".into());
    }
    if clip.track > MAX_CLIP_TRACK {
        return Err("media clip track out of range".into());
    }
    if clip.name.len() > MAX_CLIP_NAME_BYTES || clip.name.chars().any(char::is_control) {
        return Err("invalid media clip name".into());
    }
    if !clip.start_sec.is_finite() || !(0.0..=MAX_TIMELINE_SEC).contains(&clip.start_sec) {
        return Err("invalid media clip start_sec".into());
    }
    if !clip.duration_sec.is_finite()
        || clip.duration_sec <= 0.0
        || clip.duration_sec > MAX_TIMELINE_SEC
    {
        return Err("invalid media clip duration_sec".into());
    }
    if f64::from(clip.start_sec) + f64::from(clip.duration_sec) > f64::from(MAX_TIMELINE_SEC) {
        return Err("media clip end exceeds maximum timeline length".into());
    }
    if !clip.gain_db.is_finite() || !(-96.0..=24.0).contains(&clip.gain_db) {
        return Err("media clip gain_db out of range".into());
    }
    Ok(())
}

fn validate_timeline(timeline: &Timeline) -> Result<(), String> {
    if timeline.tracks.len() > MAX_TIMELINE_TRACKS {
        return Err("media driver timeline track count exceeds limit".into());
    }
    let mut track_ids = BTreeSet::new();
    let mut total_clips = 0usize;
    let mut total_channels = 0usize;
    let mut total_keys = 0usize;
    for track in &timeline.tracks {
        if !track_ids.insert(track.id) {
            return Err(format!("duplicate media driver track id {}", track.id));
        }
        if track.name.is_empty()
            || track.name.len() > MAX_TIMELINE_TEXT_BYTES
            || track.name.chars().any(char::is_control)
            || track.kind.is_empty()
            || track.kind.len() > MAX_TIMELINE_TEXT_BYTES
            || track.kind.chars().any(char::is_control)
        {
            return Err("invalid media driver track metadata".into());
        }
        total_clips = total_clips
            .checked_add(track.clips.len())
            .ok_or("media driver clip count overflow")?;
        if total_clips > MAX_TIMELINE_CLIPS {
            return Err("media driver timeline clip count exceeds limit".into());
        }
        for clip in &track.clips {
            if clip.start.0 < 0
                || clip.len.0 <= 0
                || clip.source_offset.0 < 0
                || clip
                    .start
                    .0
                    .checked_add(clip.len.0)
                    .is_none_or(|end| end > MAX_TIMELINE_TICKS)
            {
                return Err("invalid media driver clip time bounds".into());
            }
            if clip.name.is_empty()
                || clip.name.len() > MAX_TIMELINE_TEXT_BYTES
                || clip.name.chars().any(char::is_control)
                || clip.source.is_empty()
                || clip.source.len() > MAX_TIMELINE_TEXT_BYTES
                || clip.source.chars().any(char::is_control)
                || clip.source.contains('\\')
                || clip.source.contains(':')
            {
                return Err("invalid media driver clip metadata".into());
            }
        }
        total_channels = total_channels
            .checked_add(track.channels.len())
            .ok_or("media driver channel count overflow")?;
        if total_channels > MAX_TIMELINE_CHANNELS {
            return Err("media driver timeline channel count exceeds limit".into());
        }
        for chan in &track.channels {
            if chan.target.is_empty()
                || chan.target.len() > MAX_TIMELINE_TEXT_BYTES
                || chan.target.chars().any(char::is_control)
                || chan.target.contains('\\')
                || chan.target.contains(':')
            {
                return Err("invalid media driver channel target".into());
            }
            total_keys = total_keys
                .checked_add(chan.keys.len())
                .ok_or("media driver keyframe count overflow")?;
            if total_keys > MAX_TIMELINE_KEYS {
                return Err("media driver timeline keyframe count exceeds limit".into());
            }
            for key in &chan.keys {
                if !(0..=MAX_TIMELINE_TICKS).contains(&key.time.0) || !key.value.is_finite() {
                    return Err("invalid media driver keyframe".into());
                }
                if let Some([(a, b), (c, d)]) = key.handles
                    && (!a.is_finite() || !b.is_finite() || !c.is_finite() || !d.is_finite())
                {
                    return Err("non-finite media driver keyframe handles".into());
                }
            }
        }
    }
    Ok(())
}

fn validate_ws_config(c: MediaWorkspaceConfig) -> Result<(), String> {
    if !(MIN_WS_DIM..=MAX_WS_WIDTH).contains(&c.width)
        || !(MIN_WS_DIM..=MAX_WS_HEIGHT).contains(&c.height)
        || !c.width.is_multiple_of(4)
        || !c.height.is_multiple_of(4)
    {
        return Err("invalid media workspace dimensions".into());
    }
    if !(1..=MAX_FPS).contains(&c.fps)
        || !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&c.sample_rate)
        || !c.sample_rate.is_multiple_of(c.fps)
    {
        return Err("invalid media workspace clock".into());
    }
    let min_cache = (c.width as usize)
        .checked_mul(c.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or("media workspace frame size overflow")?;
    if c.cache_bytes < min_cache || c.cache_bytes > MAX_WS_CACHE_BYTES {
        return Err("invalid media workspace cache_bytes".into());
    }
    Ok(())
}

/// Shared by restore, interactive preview and delivery. Check the whole edit
/// before loading a single source, including the generated audio lanes.
pub(crate) fn validate_live_audio_budget(
    media: &MediaStudioState,
    config: MediaWorkspaceConfig,
) -> Result<(), String> {
    let per_frame = u64::from(
        config
            .sample_rate
            .checked_div(config.fps)
            .filter(|&n| n != 0)
            .ok_or("invalid media workspace clock")?,
    );
    let mut total_samples = 0u64;
    for clip in &media.clips {
        if !clip.start_sec.is_finite() || !clip.duration_sec.is_finite() {
            return Err("invalid media clip interval".into());
        }
        let (start, frames) = crate::media_workspace::clip_frames(clip, config.fps);
        start
            .checked_add(frames)
            .and_then(|end| end.checked_mul(per_frame))
            .ok_or("media clip interval overflow")?;
        if clip.track == 0 {
            continue;
        }
        let samples = frames
            .checked_mul(per_frame)
            .ok_or("media audio sample count overflow")?;
        total_samples = total_samples
            .checked_add(samples)
            .ok_or("media audio total sample count overflow")?;
        if total_samples > MAX_LIVE_AUDIO_SAMPLES {
            return Err("media workspace audio buffer exceeds size limit".into());
        }
    }
    Ok(())
}

fn validate_grade(g: ColorWheelsGrade) -> Result<(), String> {
    for v in g.lift {
        if !v.is_finite() || !(-10.0..=10.0).contains(&v) {
            return Err("invalid media grade lift".into());
        }
    }
    for v in g.gamma {
        if !v.is_finite() || !(1e-4..=10.0).contains(&v) {
            return Err("invalid media grade gamma".into());
        }
    }
    for v in g.gain {
        if !v.is_finite() || !(0.0..=100.0).contains(&v) {
            return Err("invalid media grade gain".into());
        }
    }
    if !g.saturation.is_finite() || !(0.0..=10.0).contains(&g.saturation) {
        return Err("invalid media grade saturation".into());
    }
    if !g.exposure_stops.is_finite() || !(-20.0..=20.0).contains(&g.exposure_stops) {
        return Err("invalid media grade exposure_stops".into());
    }
    Ok(())
}

fn validate_display_str(name: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > MAX_DISPLAY_STR_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(format!("invalid media display {name}"));
    }
    Ok(())
}

fn expected_cube_lut_bytes(size: usize) -> Result<usize, String> {
    if !(2..=65).contains(&size) {
        return Err(format!("ws_cube_lut size {size} outside 2..=65"));
    }
    let bytes = size
        .checked_mul(size)
        .and_then(|n| n.checked_mul(size))
        .and_then(|n| n.checked_mul(24))
        .ok_or("ws_cube_lut size overflow")?;
    if bytes > MAX_PAYLOAD_BYTES {
        return Err("ws_cube_lut exceeds payload size limit".into());
    }
    Ok(bytes)
}

fn expected_baked_lut_bytes(size: u32) -> Result<usize, String> {
    if !(MIN_BAKED_LUT3D_SIZE..=MAX_BAKED_LUT3D_SIZE).contains(&size) {
        return Err(format!(
            "baked_lut3d size {size} outside {MIN_BAKED_LUT3D_SIZE}..={MAX_BAKED_LUT3D_SIZE}"
        ));
    }
    let n = size as usize;
    let bytes = n
        .checked_mul(n)
        .and_then(|v| v.checked_mul(n))
        .and_then(|v| v.checked_mul(16))
        .ok_or("baked_lut3d size overflow")?;
    if bytes > MAX_PAYLOAD_BYTES {
        return Err("baked_lut3d exceeds payload size limit".into());
    }
    Ok(bytes)
}

fn build_media_studio_state(
    clips: Vec<MediaClip>,
    selected_clip_idx: usize,
    playhead_sec: f32,
    timeline_len_sec: f32,
) -> MediaStudioState {
    let mut state = MediaStudioState::default();
    let max_id = clips.iter().map(|c| c.id).max().unwrap_or(0);
    state.ensure_next_clip_id_above(max_id);
    state.clips = clips;
    state.selected_clip_idx = selected_clip_idx;
    state.playhead_sec = playhead_sec;
    state.playing = false;
    state.timeline_len_sec = timeline_len_sec;
    state.last_edl_bytes = 0;
    state.last_mp4_bytes = 0;
    state
}

// ---------------------------------------------------------------------------
// Low-level line / framing / scalar / hex / base64 helpers

fn clean_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

fn clean_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn take_line<'a>(cursor: &mut &'a str, err: &str) -> Result<&'a str, String> {
    let (line, rest) = cursor.split_once('\n').ok_or_else(|| err.to_string())?;
    *cursor = rest;
    Ok(line)
}

fn take_kv<'a>(cursor: &mut &'a str, prefix: &str) -> Result<&'a str, String> {
    let line = take_line(cursor, &format!("truncated before {prefix}"))?;
    line.strip_prefix(prefix)
        .ok_or_else(|| format!("expected media field '{prefix}'"))
}

fn parse_kv_line<T: std::str::FromStr>(cursor: &mut &str, prefix: &str) -> Result<T, String> {
    let val = take_kv(cursor, prefix)?;
    if val.is_empty() || val.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(format!("invalid integer for '{prefix}'"));
    }
    val.parse()
        .map_err(|_| format!("invalid value for '{prefix}'"))
}

fn take_framed_bytes<'a>(cursor: &mut &'a str, len: usize, label: &str) -> Result<&'a str, String> {
    let (body, after) = cursor
        .split_at_checked(len)
        .ok_or_else(|| format!("truncated or invalid UTF-8 in media {label}"))?;
    let rest = after
        .strip_prefix('\n')
        .ok_or_else(|| format!("unterminated media {label} payload"))?;
    *cursor = rest;
    Ok(body)
}

fn parse_bool_flag(s: &str, field: &str) -> Result<bool, String> {
    match s {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(format!("invalid boolean flag for {field}")),
    }
}

fn parse_finite_f32(s: &str, field: &str) -> Result<f32, String> {
    if s.is_empty() || s.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(format!("invalid float for {field}"));
    }
    let v: f32 = s
        .parse()
        .map_err(|_| format!("invalid float for {field}"))?;
    if !v.is_finite() {
        return Err(format!("non-finite float for {field}"));
    }
    Ok(v)
}

fn parse_finite_f64(s: &str, field: &str) -> Result<f64, String> {
    if s.is_empty() || s.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(format!("invalid float for {field}"));
    }
    let v: f64 = s
        .parse()
        .map_err(|_| format!("invalid float for {field}"))?;
    if !v.is_finite() {
        return Err(format!("non-finite float for {field}"));
    }
    Ok(v)
}

fn encode_hex_str(s: &str) -> String {
    if s.is_empty() {
        return "-".into();
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(s.len() * 2);
    for &b in s.as_bytes() {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_str(s: &str, max_bytes: usize, field: &str) -> Result<String, String> {
    if s == "-" {
        return Ok(String::new());
    }
    if s.is_empty() || !s.len().is_multiple_of(2) || s.len() / 2 > max_bytes {
        return Err(format!("invalid hex length for {field}"));
    }
    let mut bytes = Vec::with_capacity(s.len() / 2);
    let raw = s.as_bytes();
    for pair in raw.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0]).ok_or_else(|| format!("invalid hex byte in {field}"))?;
        let lo = hex_nibble(pair[1]).ok_or_else(|| format!("invalid hex byte in {field}"))?;
        bytes.push((hi << 4) | lo);
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("invalid UTF-8 in {field}"))?;
    if text.chars().any(char::is_control) {
        return Err(format!("control character in {field}"));
    }
    Ok(text)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((n >> 18) & 63) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_base64(input: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let max_encoded = max_bytes.div_ceil(3).saturating_mul(4);
    if bytes.len() > max_encoded {
        return Err("base64 payload exceeds size limit".into());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let last_quartet = bytes.len() - 4;
    for (offset, q) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = offset * 4 == last_quartet;
        let v0 = b64_val(q[0]).ok_or("invalid base64 character")?;
        let v1 = b64_val(q[1]).ok_or("invalid base64 character")?;
        if q[2] == b'=' {
            if !is_last || q[3] != b'=' || (v1 & 0x0f) != 0 {
                return Err("invalid base64 padding".into());
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if q[3] == b'=' {
            if !is_last {
                return Err("invalid base64 padding".into());
            }
            let v2 = b64_val(q[2]).ok_or("invalid base64 character")?;
            if (v2 & 0x03) != 0 {
                return Err("non-canonical base64 padding".into());
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        } else {
            let v2 = b64_val(q[2]).ok_or("invalid base64 character")?;
            let v3 = b64_val(q[3]).ok_or("invalid base64 character")?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        }
        if out.len() > max_bytes {
            return Err("decoded base64 exceeds size limit".into());
        }
    }
    Ok(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio_shell::StudioId;
    use motion_graphics::{LayerContent, MotionLayer, ShapedTextStyle, Transform2D};
    use std::path::Path;
    use timeline::edit::Edit;

    const TEST_WS_CONFIG: MediaWorkspaceConfig = MediaWorkspaceConfig {
        width: 128,
        height: 72,
        fps: 24,
        sample_rate: 48_000,
        cache_bytes: 4 << 20,
    };

    fn test_fonts() -> Vec<FontFace> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../platform/text/tests/fonts");
        ["latin_regular.ttf", "hebrew.ttf"]
            .iter()
            .map(|name| FontFace::from_file(&dir.join(name)).expect("bundled test font"))
            .collect()
    }

    fn test_title_comp(w: usize, h: usize) -> MotionComp {
        let mut comp = MotionComp::new(w, h, 4096, 8, 256, 1.5).unwrap();
        for f in test_fonts() {
            comp.add_font(f);
        }
        comp.add_layer(MotionLayer {
            id: 0,
            parent: None,
            transform: Transform2D {
                tx: 8.0,
                ty: h as f64 * 0.55,
                ..Transform2D::default()
            },
            tx_expr: None,
            ty_expr: None,
            content: LayerContent::ShapedText {
                style: ShapedTextStyle::new("Broadsword — שלום", 18.0, [255, 240, 210, 255]),
                opacity: 0.95,
            },
        })
        .unwrap();
        comp
    }

    fn tiny_cube_lut() -> Lut3D {
        let mut data = Vec::with_capacity(8);
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    data.push([f64::from(r) * 0.9, f64::from(g) * 0.95, f64::from(b)]);
                }
            }
        }
        Lut3D {
            size: 2,
            domain_min: [0.0, 0.0, 0.0],
            domain_max: [1.0, 1.0, 1.0],
            data,
        }
    }

    fn tiny_baked_lut(domain: LutDomain) -> BakedLut3D {
        let mut data = Vec::with_capacity(8);
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    data.push([r as f32 * 0.85, g as f32 * 0.9, b as f32 * 0.95, 1.0]);
                }
            }
        }
        BakedLut3D {
            size: 2,
            domain,
            data,
        }
    }

    #[test]
    fn default_app_captures_none_and_scrub_only_stays_unauthored() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        assert!(!is_authored(&app));
        assert_eq!(capture(&app).unwrap(), None);
        assert_eq!(dirty_digest(&app).unwrap(), None);

        app.workspace.interactive.media.scrub_to(9.5);
        app.workspace.interactive.media.playing = true;
        assert!(!is_authored(&app));
        assert_eq!(capture(&app).unwrap(), None);
    }

    #[test]
    fn clips_and_driver_timeline_roundtrip_faithfully() {
        let mut src = DesktopStudioApp::new_cpu_preview();
        src.select_studio(StudioId::Media);
        src.workspace.interactive.media.timeline_len_sec = 24.0;
        src.workspace.interactive.media.scrub_to(18.5);
        src.workspace.interactive.media.selected_clip_idx = 0;
        src.workspace.interactive.media.trim_selected(-1.5);
        src.workspace.interactive.media.adjust_gain(-3.5);
        assert!(src.split_media_clip().unwrap());
        src.workspace.interactive.media.clips[1].name = "Shot — Café 01".to_string();
        src.workspace.interactive.media.selected_clip_idx = 2;
        let last_vid_clip = src.timeline_view.timeline.tracks[2].clips.len() - 1;
        src.apply_timeline_edit(Edit::MoveClip {
            track: 2,
            clip: last_vid_clip,
            delta: Time(TICKS_PER_SECOND),
        })
        .unwrap();
        src.apply_timeline_edit(Edit::MoveKey {
            track: 0,
            channel: 0,
            key: 1,
            time: Time(3 * TICKS_PER_SECOND),
        })
        .unwrap();

        let payload = capture(&src).unwrap().expect("authored media doc");
        assert!(is_authored(&src));

        let prepared = prepare(&payload).unwrap();
        let mut dst = DesktopStudioApp::new_cpu_preview();
        install(&mut dst, prepared);

        assert_eq!(
            dst.workspace.interactive.media.clips,
            src.workspace.interactive.media.clips
        );
        assert_eq!(
            dst.workspace.interactive.media.selected_clip_idx,
            src.workspace.interactive.media.selected_clip_idx
        );
        assert_eq!(
            dst.workspace.interactive.media.timeline_len_sec,
            src.workspace.interactive.media.timeline_len_sec
        );
        assert_eq!(
            dst.workspace.interactive.media.playhead_sec,
            src.workspace.interactive.media.playhead_sec
        );
        assert!(!dst.workspace.interactive.media.playing);
        assert_eq!(dst.timeline_view.timeline, src.timeline_view.timeline);
        assert_eq!(dst.timeline_view.zoom(), src.timeline_view.zoom());
        assert_eq!(dst.timeline_view.scroll(), src.timeline_view.scroll());

        // Subsequent split must allocate a fresh non-colliding clip id.
        dst.workspace.interactive.media.selected_clip_idx = 2;
        assert!(dst.workspace.interactive.media.split_selected_at_playhead());
        let ids: BTreeSet<u32> = dst
            .workspace
            .interactive
            .media
            .clips
            .iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids.len(), dst.workspace.interactive.media.clips.len());
    }

    #[test]
    fn live_workspace_grade_display_and_unicode_title_roundtrip_pixel_identical() {
        let mut src = DesktopStudioApp::new_cpu_preview();
        src.select_studio(StudioId::Media);
        src.workspace.interactive.media.trim_selected(-1.0);
        src.workspace.interactive.media.scrub_to(1.25);
        src.open_media_workspace_with(TEST_WS_CONFIG).unwrap();
        let grade = ColorWheelsGrade {
            lift: [0.02, -0.01, 0.03],
            gamma: [1.15, 1.0, 0.92],
            gain: [1.08, 0.98, 0.9],
            saturation: 0.85,
            exposure_stops: 0.35,
        };
        let display = ColorPipelineSpec::rust_view(OcioViewConfig {
            config_id: "media-test-view".into(),
            working_space: WorkingSpace::AcesCg,
            view: ViewTransform::KhronosPbrNeutral,
            exposure_stops: 0.25,
            look_lut: Some(tiny_cube_lut()),
        });
        {
            let ws = src.media_workspace_mut().unwrap();
            ws.set_grade(grade).unwrap();
            ws.set_display(display.clone()).unwrap();
            ws.set_title(test_title_comp(128, 72), 0.5).unwrap();
        }
        let expected_frame = src.media_workspace_frame().unwrap().clone();

        let payload = capture(&src).unwrap().expect("authored live workspace");
        let prepared = prepare(&payload).unwrap();

        let mut dst = DesktopStudioApp::new_cpu_preview();
        dst.select_studio(StudioId::Media);
        install(&mut dst, prepared);

        let ws = dst.media_workspace().expect("live workspace restored");
        assert_eq!(ws.config(), TEST_WS_CONFIG);
        assert_eq!(ws.grade(), grade);
        assert_eq!(ws.display(), &display);
        assert_eq!(ws.title_start_sec(), Some(0.5));
        assert_eq!(ws.title_comp().unwrap().layers.len(), 1);
        assert_eq!(ws.title_comp().unwrap().fonts().len(), 2);

        let restored_frame = dst.media_workspace_frame().unwrap().clone();
        assert_eq!(restored_frame, expected_frame);
    }

    #[test]
    fn baked_and_cube_lut_display_specs_roundtrip() {
        for display in [
            ColorPipelineSpec::baked_lut3d(tiny_baked_lut(LutDomain::unit_linear()), false),
            ColorPipelineSpec::baked_lut3d(tiny_baked_lut(LutDomain::aces_hdr_default()), true),
            ColorPipelineSpec::cube_lut3d(tiny_cube_lut()),
        ] {
            let mut src = DesktopStudioApp::new_cpu_preview();
            src.select_studio(StudioId::Media);
            src.open_media_workspace_with(TEST_WS_CONFIG).unwrap();
            src.media_workspace_mut()
                .unwrap()
                .set_display(display.clone())
                .unwrap();

            let payload = capture(&src).unwrap().unwrap();
            let prepared = prepare(&payload).unwrap();
            let mut dst = DesktopStudioApp::new_cpu_preview();
            install(&mut dst, prepared);
            assert_eq!(dst.media_workspace().unwrap().display(), &display);
        }
    }

    #[test]
    fn dirty_digest_ignores_playhead_and_reset_preserves_playhead() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.media.trim_selected(1.0);
        let d1 = dirty_digest(&app).unwrap().expect("authored");
        app.workspace.interactive.media.scrub_to(6.25);
        let d2 = dirty_digest(&app).unwrap().expect("authored");
        assert_eq!(d1, d2, "playhead scrub must not change dirty digest");

        app.workspace.interactive.media.adjust_gain(-2.0);
        let d3 = dirty_digest(&app).unwrap().expect("authored");
        assert_ne!(d1, d3, "clip gain edit must change dirty digest");

        reset(&mut app);
        assert!(!is_authored(&app));
        assert_eq!(app.workspace.interactive.media.playhead_sec, 6.25);
        assert_eq!(
            app.workspace.interactive.media.clips,
            MediaStudioState::default().clips
        );
    }

    #[test]
    fn rejects_corrupt_truncated_unknown_version_and_trailing_garbage() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.media.trim_selected(1.0);
        let valid = capture(&app).unwrap().unwrap();

        assert!(prepare("").is_err());
        assert!(prepare("BSMEDIA 2\n").is_err());
        assert!(prepare("NOT_A_MEDIA_DOC\n").is_err());

        // Every truncation point must fail cleanly without panicking.
        for cut in [1, 10, valid.len() / 3, valid.len() / 2, valid.len() - 1] {
            if valid.is_char_boundary(cut) {
                assert!(prepare(&valid[..cut]).is_err(), "accepted cut at {cut}");
            }
        }

        // Trailing garbage after end marker must fail.
        let with_trailing = format!("{valid}extra=1\n");
        assert!(prepare(&with_trailing).is_err());
    }

    #[test]
    fn rejects_nan_inf_negative_durations_invalid_bounds_and_duplicates() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.media.trim_selected(1.0);
        let valid = capture(&app).unwrap().unwrap();

        let assert_mutated_rejected = |from: &str, to: &str, label: &str| {
            let mutated = valid.replace(from, to);
            assert_ne!(mutated, valid, "test mutation '{label}' did not match");
            assert!(
                prepare(&mutated).is_err(),
                "expected rejection for '{label}'"
            );
        };

        assert_mutated_rejected("playhead_sec=2", "playhead_sec=NaN", "NaN playhead");
        assert_mutated_rejected("timeline_len_sec=16", "timeline_len_sec=inf", "Inf len");
        assert_mutated_rejected("playhead_sec=2", "playhead_sec=99", "playhead past end");
        assert_mutated_rejected(
            "selected_clip_idx=0",
            "selected_clip_idx=99",
            "selected_clip_idx OOB",
        );
        assert_mutated_rejected("clip=1 0 0 5.5 0 ", "clip=1 0 0 -1.0 0 ", "negative dur");
        assert_mutated_rejected("clip=1 0 0 5.5 0 ", "clip=1 0 0 0 0 ", "zero dur");
        assert_mutated_rejected("clip=2 ", "clip=1 ", "duplicate clip id");
        assert_mutated_rejected("clip_count=4", "clip_count=999", "excessive clip count");
        assert_mutated_rejected("timeline_zoom=20", "timeline_zoom=0", "zero zoom");
    }

    #[test]
    fn rejects_oversized_payload_and_bad_live_workspace_fields() {
        let oversized = "BSMEDIA 1\n".to_string() + &"a".repeat(MAX_PAYLOAD_BYTES + 16);
        assert!(prepare(&oversized).is_err());

        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::Media);
        app.open_media_workspace_with(TEST_WS_CONFIG).unwrap();
        let valid = capture(&app).unwrap().unwrap();

        let assert_mutated_rejected = |from: &str, to: &str, label: &str| {
            let mutated = valid.replace(from, to);
            assert_ne!(mutated, valid, "test mutation '{label}' did not match");
            assert!(
                prepare(&mutated).is_err(),
                "expected rejection for '{label}'"
            );
        };

        assert_mutated_rejected("ws_config=128 72 24 ", "ws_config=128 72 0 ", "zero fps");
        assert_mutated_rejected("ws_config=128 72 ", "ws_config=127 72 ", "unaligned width");
        assert_mutated_rejected(
            "ws_grade=0 0 0 1 1 1 ",
            "ws_grade=NaN 0 0 1 1 1 ",
            "NaN grade",
        );
        assert_mutated_rejected(
            "ws_grade=0 0 0 1 1 1 ",
            "ws_grade=0 0 0 0 1 1 ",
            "zero gamma",
        );
        assert_mutated_rejected(
            "ws_display=rust_view ",
            "ws_display=bogus ",
            "unknown display",
        );
        // Hostile multi-hour audio clip when live_workspace=1 must be rejected before allocating.
        assert_mutated_rejected(
            "clip=3 1 0 11 -4 ",
            "clip=3 1 0 36000 -4 ",
            "hostile audio buffer DoS",
        );
    }
}
