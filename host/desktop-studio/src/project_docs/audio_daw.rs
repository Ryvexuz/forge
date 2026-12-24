//! Fail-closed persistence for the Audio Studio step pattern and the Live DAW v2
//! workspace (`StudioSessionData::studio_docs` key `"audio_daw"`).
//!
//! Uses the two-phase atomic contract shared by sibling `project_docs` modules:
//! - [`capture`] serializes `app.workspace.interactive.audio` (the authored
//!   pattern: tempo, stereo flag, four step tracks with mute/gain, master FX
//!   preset and selected track) plus the open DAW v2 workspace (workspace BPM
//!   and the byte-faithful `BSDAW2LE` project with cross-checked strip/clip
//!   metadata) into deterministic canonical JSON. Returns `Ok(None)` when the
//!   pattern is at its fresh default and no DAW v2 workspace is open.
//! - [`prepare`] purely parses and fail-closed validates the payload without
//!   mutating [`DesktopStudioApp`].
//! - [`install`] and [`reset`] infallibly restore validated state (or defaults).
//! - [`dirty_digest`] is the SHA-256 hex digest of the canonical capture.
//!
//! An opt-in `.bsproject` holds larger songs. [`capture_archive`] and
//! [`prepare_archive`] write and read the same canonical text within the
//! standalone `.daw` bounds, while [`capture`] and [`prepare`] keep the
//! embedded session bounds. The project bytes are `daw_v2.project_hex`.
//!
//! The `"audio_daw"` key is distinct from the unmanaged legacy `"daw"` key.
//! Transient playback state (play flag, playhead, meters, last WAV size) and
//! derived DAW renders (bounces, live reports, the CLAP discovery catalog) are
//! not persisted: they are caches rebuilt from the persisted document.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::DesktopStudioApp;
use crate::daw_workspace::{DAW_SAMPLE_RATE, DawUiSummary, DawWorkspace};
use crate::document_undo::DocumentKind;
use crate::studio_shell::{AudioMasterFx, AudioPatternState, StudioId, StudioMode};
use daw::project::Format;
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_canonical};
use foundation::sha256::{Sha256Hasher, bytes_to_hex, sha256_hex};

/// Canonical `StudioSessionData::studio_docs` key (distinct from unmanaged `"daw"`).
pub const DOC_KEY: &str = "audio_daw";

/// Self-identifying format tag stored inside the JSON envelope.
pub const FORMAT_TAG: &str = "broadsword.audio_daw";

/// Supported schema version for `"audio_daw"` project documents.
pub const FORMAT_VERSION: u64 = 1;

/// Maximum accepted payload size (4 MiB, bounded below `session::MAX_DOCS_BYTES`).
pub const MAX_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

/// Largest v2 project a standalone `.daw` file holds (matching
/// `daw::project::storage`).
const MAX_DAW_V2_BYTES: usize = 160 * 1024 * 1024;

/// Largest `.bsproject` document: a full standalone song as hex, plus the
/// embedded payload bound for the pattern and metadata around it.
pub(crate) const ARCHIVE_BYTES: usize = 2 * MAX_DAW_V2_BYTES + MAX_PAYLOAD_BYTES;

/// Size bounds of one of the two containers of the document.
#[derive(Clone, Copy)]
struct Bounds {
    payload: usize,
    project: usize,
}

/// Inside a `.bssession`.
const EMBEDDED: Bounds = Bounds {
    payload: MAX_PAYLOAD_BYTES,
    project: MAX_PAYLOAD_BYTES / 2,
};

/// Beside an opt-in `.bsproject`.
const ARCHIVE: Bounds = Bounds {
    payload: ARCHIVE_BYTES,
    project: MAX_DAW_V2_BYTES,
};

/// Inclusive tempo bounds shared by the pattern and the DAW v2 workspace.
pub const MIN_BPM: f64 = 20.0;
/// Inclusive upper tempo bound.
pub const MAX_BPM: f64 = 300.0;
/// Inclusive upper bound of a pattern track gain (matches `adjust_track_gain`).
pub const MAX_TRACK_GAIN: f32 = 1.5;
/// Maximum byte length of a track or clip name (matches `daw::project`).
pub const MAX_NAME_BYTES: usize = 64;
/// Maximum number of DAW v2 tracks accepted in a document.
pub const MAX_DAW_TRACKS: usize = 256;
/// Maximum number of DAW v2 insert entries accepted in a document.
pub const MAX_DAW_INSERTS: usize = 256;

const PATTERN_TRACKS: usize = 4;
const PATTERN_STEPS: usize = 16;
const MAX_JSON_DEPTH: usize = 8;
const MAX_PLUGIN_ID_BYTES: usize = 256;
const MAX_LANE_POINTS: usize = 1_000_000;
const MAX_NOTES: usize = 1_000_000;

const ROOT_KEYS: &[&str] = &["daw_v2", "format", "pattern", "sample_rate", "version"];
const PATTERN_KEYS: &[&str] = &[
    "bpm",
    "master_fx",
    "selected_track",
    "stereo_export",
    "tracks",
];
const PATTERN_TRACK_KEYS: &[&str] = &["gain", "muted", "name", "steps"];
const DAW_KEYS: &[&str] = &["bpm", "inserts", "project_hex", "tracks"];
const DAW_TRACK_KEYS: &[&str] = &["gain_points", "kind", "mute", "name", "notes", "pan"];
const DAW_INSERT_KEYS: &[&str] = &["plugin_id", "track"];

/// Validated Audio Studio step-pattern state (the persisted subset of
/// [`AudioPatternState`]).
#[derive(Clone, Debug, PartialEq)]
pub struct AudioPatternDoc {
    pub bpm: f32,
    pub stereo_export: bool,
    pub steps: [[bool; PATTERN_STEPS]; PATTERN_TRACKS],
    pub track_muted: [bool; PATTERN_TRACKS],
    pub track_gain: [f32; PATTERN_TRACKS],
    pub selected_track: usize,
    pub master_fx: AudioMasterFx,
}

impl AudioPatternDoc {
    fn from_state(state: &AudioPatternState) -> Self {
        Self {
            bpm: state.bpm,
            stereo_export: state.stereo_export,
            steps: state.steps,
            track_muted: state.track_muted,
            track_gain: state.track_gain,
            selected_track: state.selected_track,
            master_fx: state.master_fx,
        }
    }

    fn apply_to(&self, state: &mut AudioPatternState) {
        state.bpm = self.bpm;
        state.stereo_export = self.stereo_export;
        state.steps = self.steps;
        state.track_muted = self.track_muted;
        state.track_gain = self.track_gain;
        state.selected_track = self.selected_track;
        state.master_fx = self.master_fx;
    }

    fn validate(&self) -> Result<(), String> {
        validate_bpm(f64::from(self.bpm), "pattern.bpm")?;
        for (idx, &gain) in self.track_gain.iter().enumerate() {
            if !gain.is_finite() || !(0.0..=MAX_TRACK_GAIN).contains(&gain) {
                return Err(format!(
                    "audio_daw pattern.tracks[{idx}].gain {gain} out of range 0..={MAX_TRACK_GAIN}"
                ));
            }
        }
        if self.selected_track >= PATTERN_TRACKS {
            return Err(format!(
                "audio_daw pattern.selected_track {} out of range 0..{PATTERN_TRACKS}",
                self.selected_track
            ));
        }
        Ok(())
    }
}

/// Strip/clip metadata of one DAW v2 track, cross-checked against the project bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct DawTrackMeta {
    pub name: String,
    pub midi: bool,
    pub pan: f64,
    pub mute: bool,
    pub gain_points: usize,
    pub notes: usize,
}

/// Validated DAW v2 workspace document: a loaded workspace plus its metadata.
pub struct PreparedDawV2 {
    workspace: DawWorkspace,
    project_bytes: Vec<u8>,
    tracks: Vec<DawTrackMeta>,
    inserts: Vec<(String, String)>,
}

impl PreparedDawV2 {
    /// Workspace tempo in BPM.
    #[must_use]
    pub fn bpm(&self) -> f64 {
        self.workspace.bpm()
    }

    /// Canonical `BSDAW2LE` project bytes.
    #[must_use]
    pub fn project_bytes(&self) -> &[u8] {
        &self.project_bytes
    }

    /// Track strip/clip metadata in project order (audio takes, then MIDI tracks).
    #[must_use]
    pub fn tracks(&self) -> &[DawTrackMeta] {
        &self.tracks
    }

    /// `(track, plugin_id)` insert chain entries in project order.
    #[must_use]
    pub fn inserts(&self) -> &[(String, String)] {
        &self.inserts
    }
}

impl fmt::Debug for PreparedDawV2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedDawV2")
            .field("bpm", &self.workspace.bpm())
            .field("project_bytes", &self.project_bytes.len())
            .field("tracks", &self.tracks)
            .field("inserts", &self.inserts)
            .finish()
    }
}

/// Fully validated Audio Studio document ready for infallible installation.
#[derive(Debug)]
pub struct PreparedAudioDaw {
    pattern: AudioPatternDoc,
    daw: Option<PreparedDawV2>,
}

impl PreparedAudioDaw {
    /// Validated step-pattern state.
    #[must_use]
    pub fn pattern(&self) -> &AudioPatternDoc {
        &self.pattern
    }

    /// Validated DAW v2 workspace document, if one was open when captured.
    #[must_use]
    pub fn daw_v2(&self) -> Option<&PreparedDawV2> {
        self.daw.as_ref()
    }
}

/// Captures the Audio Studio pattern and open DAW v2 workspace into a
/// deterministic, versioned UTF-8 JSON payload.
///
/// Returns `Ok(None)` when the pattern is at its fresh default and no DAW v2
/// workspace is open.
pub fn capture(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    capture_within(app, EMBEDDED)
}

/// [`capture`] for a `.bsproject`, within the standalone `.daw` bounds.
pub(crate) fn capture_archive(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    capture_within(app, ARCHIVE)
}

fn capture_within(app: &DesktopStudioApp, bounds: Bounds) -> Result<Option<String>, String> {
    let pattern = AudioPatternDoc::from_state(&app.workspace.interactive.audio);
    let daw = app.daw_workspace();
    if daw.is_none() && pattern == default_pattern() {
        return Ok(None);
    }
    encode(&pattern, daw, bounds).map(Some)
}

/// Pure, fail-closed parser and validator for `"audio_daw"` payloads.
/// Performs zero mutation of [`DesktopStudioApp`].
pub fn prepare(payload: &str) -> Result<PreparedAudioDaw, String> {
    prepare_within(payload, EMBEDDED)
}

/// [`prepare`] for a document stored by a `.bsproject`.
pub(crate) fn prepare_archive(payload: &str) -> Result<PreparedAudioDaw, String> {
    prepare_within(payload, ARCHIVE)
}

fn prepare_within(payload: &str, bounds: Bounds) -> Result<PreparedAudioDaw, String> {
    if payload.is_empty() {
        return Err("audio_daw payload is empty".into());
    }
    if payload.len() > bounds.payload {
        return Err(format!(
            "audio_daw payload ({} bytes) exceeds limit ({} bytes)",
            payload.len(),
            bounds.payload
        ));
    }
    let root =
        parse_json_with_options(payload, JsonOptions::strict(bounds.payload, MAX_JSON_DEPTH))
            .map_err(|e| format!("malformed audio_daw JSON: {e}"))?;
    let root = require_exact_object(&root, ROOT_KEYS, "root")?;

    let format = require_str(root, "format", "root")?;
    if format != FORMAT_TAG {
        return Err(format!(
            "unsupported audio_daw format `{format}` (expected `{FORMAT_TAG}`)"
        ));
    }
    let version = root
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or("audio_daw `version` must be a non-negative integer")?;
    if version != FORMAT_VERSION {
        return Err(format!(
            "unsupported audio_daw version {version} (expected {FORMAT_VERSION})"
        ));
    }
    let sample_rate = root
        .get("sample_rate")
        .and_then(JsonValue::as_u64)
        .ok_or("audio_daw `sample_rate` must be a non-negative integer")?;
    if sample_rate != u64::from(DAW_SAMPLE_RATE) {
        return Err(format!(
            "unsupported audio_daw sample_rate {sample_rate} (expected {DAW_SAMPLE_RATE})"
        ));
    }

    let pattern = parse_pattern(root.get("pattern").ok_or("audio_daw missing `pattern`")?)?;
    let daw = match root.get("daw_v2").ok_or("audio_daw missing `daw_v2`")? {
        JsonValue::Null => None,
        value => Some(parse_daw(value)?),
    };
    Ok(PreparedAudioDaw { pattern, daw })
}

/// Infallibly installs a validated [`PreparedAudioDaw`] into [`DesktopStudioApp`].
///
/// The pattern's transient playback state is reset (stopped, playhead at 0,
/// meters cleared). A document DAW v2 workspace replaces any open one; a
/// document without one closes it. The DAW v2 workspace is exclusive with the
/// Offline Mix editor, so while an Offline Mix is open the DAW v2 part is left
/// untouched and `mode_status` says so (the step pattern is still installed).
pub fn install(app: &mut DesktopStudioApp, doc: PreparedAudioDaw) {
    let mut state = AudioPatternState::default();
    doc.pattern.apply_to(&mut state);
    app.workspace.interactive.audio = state;
    match doc.daw {
        Some(daw) => install_daw(app, daw.workspace),
        None => close_daw(app),
    }
    reset_audio_history(app);
}

/// Resets the Audio Studio pattern to defaults and closes the DAW v2 workspace.
pub fn reset(app: &mut DesktopStudioApp) {
    app.workspace.interactive.audio = AudioPatternState::default();
    close_daw(app);
    reset_audio_history(app);
}

fn reset_audio_history(app: &mut DesktopStudioApp) {
    // Equal pattern bytes can still belong to a different project. Forget the
    // previous edits without declaring an unknown save point clean on direct load.
    let pattern_clean = !app.document_is_dirty(DocumentKind::AudioPattern);
    app.clear_document_history(DocumentKind::AudioPattern, pattern_clean);
    // The prepared song replaces the workspace that received Studio's limits
    // at open. Apply them to the installed workspace, including in-place loads.
    app.clear_document_history(DocumentKind::Daw, true);
}

/// Deterministic SHA-256 hex digest of the persisted Audio Studio state, or
/// `Ok(None)` when [`capture`] would return `Ok(None)`.
pub fn dirty_digest(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    Ok(capture(app)?.map(|payload| sha256_hex(payload.as_bytes())))
}

/// [`dirty_digest`] for unsaved-change tracking, which must also compare songs
/// that only a `.bsproject` can hold. Equal to it whenever both succeed.
///
/// It is the digest of [`capture_archive`]'s text. Tracking runs often and a
/// song can be hundreds of megabytes of hex, so the hash of the song's part
/// of that text is kept until the song or its tempo changes.
pub(crate) fn tracking_digest(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    let Some(ws) = app.daw_workspace() else {
        return dirty_digest(app);
    };
    // The document without a song is small. Canonical keys are sorted, so the
    // song is its first member and everything after it is unaffected by it.
    let pattern = AudioPatternDoc::from_state(&app.workspace.interactive.audio);
    let frame = encode(&pattern, None, ARCHIVE)?;
    let rest = frame
        .strip_prefix(NO_SONG)
        .ok_or("audio_daw canonical key order changed")?;
    let key = (ws.project().revision(), ws.bpm().to_bits());
    SONG_HASH.with_borrow_mut(|cache| {
        let song = match cache {
            Some(song) if song.key == key => song,
            _ => cache.insert(SongHash::of(ws, key)?),
        };
        check_payload(song.len + rest.len(), ARCHIVE)?;
        let mut hash = song.hash.clone();
        hash.update(rest.as_bytes());
        Ok(Some(hash.finalize_hex()))
    })
}

/// Start of the canonical document, up to the value of `daw_v2`.
const SONG_PREFIX: &str = "{\"daw_v2\":";
/// Start of a canonical document without a song.
const NO_SONG: &str = "{\"daw_v2\":null";

/// Hash state after the canonical text up to the end of the song.
struct SongHash {
    /// Project revision and tempo bits: all that the song's text depends on.
    key: (u64, u64),
    hash: Sha256Hasher,
    /// Bytes hashed.
    len: usize,
}

impl SongHash {
    fn of(ws: &DawWorkspace, key: (u64, u64)) -> Result<Self, String> {
        #[cfg(test)]
        SONG_ENCODES.set(SONG_ENCODES.get() + 1);
        let song = to_json_canonical(&encode_daw(ws, ARCHIVE.project)?)
            .map_err(|e| format!("failed to encode audio_daw JSON: {e}"))?;
        let mut hash = Sha256Hasher::new();
        hash.update(SONG_PREFIX.as_bytes());
        hash.update(song.as_bytes());
        Ok(Self {
            key,
            hash,
            len: SONG_PREFIX.len() + song.len(),
        })
    }
}

thread_local! {
    /// One entry is enough: an app has one song, and revisions are never
    /// shared, so a different app or song only replaces it.
    static SONG_HASH: RefCell<Option<SongHash>> = const { RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static SONG_ENCODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn check_payload(len: usize, bounds: Bounds) -> Result<(), String> {
    if len > bounds.payload {
        return Err(format!(
            "encoded audio_daw payload ({len} bytes) exceeds limit ({} bytes); \
             shorten DAW v2 audio takes or save them with the DAW's own .daw file",
            bounds.payload
        ));
    }
    Ok(())
}

fn default_pattern() -> AudioPatternDoc {
    AudioPatternDoc::from_state(&AudioPatternState::default())
}

/// Runs `f` with the app temporarily in Audio Studio (the public DAW v2
/// open/close APIs are gated on it), restoring studio, mode, playtest and
/// status afterwards so installation has no side effects beyond the DAW slot.
fn with_audio_studio<R>(
    app: &mut DesktopStudioApp,
    f: impl FnOnce(&mut DesktopStudioApp) -> R,
) -> R {
    let studio = app.active_studio;
    let mode = app.workspace.active_mode;
    let playtest = app.playtest.take();
    let status = std::mem::take(&mut app.mode_status);
    app.active_studio = StudioId::Audio;
    app.workspace.active_mode = StudioMode::Audio;
    let out = f(app);
    app.active_studio = studio;
    app.workspace.active_mode = mode;
    app.playtest = playtest;
    app.mode_status = status;
    out
}

fn install_daw(app: &mut DesktopStudioApp, workspace: DawWorkspace) {
    if let Some(slot) = app.daw_workspace_mut() {
        *slot = workspace;
    } else {
        let opened = with_audio_studio(app, |app| match app.open_daw_workspace() {
            Ok(slot) => {
                *slot = workspace;
                true
            }
            Err(_) => false,
        });
        if !opened {
            app.mode_status =
                "Close Offline Mix, then reload the project to restore its DAW v2 Workspace".into();
            return;
        }
    }
    sync_daw_summary(app);
}

fn close_daw(app: &mut DesktopStudioApp) {
    if app.daw_workspace().is_none() {
        return;
    }
    // Gated only on being in Audio Studio, which `with_audio_studio` guarantees.
    let closed = with_audio_studio(app, DesktopStudioApp::close_daw_workspace);
    debug_assert!(closed.is_ok(), "close_daw_workspace failed: {closed:?}");
    sync_daw_summary(app);
}

fn sync_daw_summary(app: &mut DesktopStudioApp) {
    let summary = match app.daw_workspace() {
        Some(ws) => DawUiSummary {
            active: true,
            track_count: ws.project().strips().count(),
            midi_track_count: ws.midi_track_count(),
            insert_count: ws.project().inserts().count(),
            discovered_plugins: ws.catalog().len(),
            last_blocks: ws.last_live_report().map_or(0, |r| r.blocks),
            last_xruns: ws.last_live_report().map_or(0, |r| r.xruns),
            last_master_bytes: ws.last_bounce().map_or(0, |b| b.master.len()),
            last_driver: ws
                .last_live_report()
                .map_or_else(String::new, |r| r.driver.clone()),
        },
        None => DawUiSummary::default(),
    };
    app.workspace.interactive.daw_ui = summary;
}

fn validate_bpm(bpm: f64, name: &str) -> Result<(), String> {
    if !bpm.is_finite() || !(MIN_BPM..=MAX_BPM).contains(&bpm) {
        return Err(format!(
            "audio_daw `{name}` {bpm} out of range {MIN_BPM}..={MAX_BPM}"
        ));
    }
    Ok(())
}

fn validate_name(value: &str, name: &str) -> Result<(), String> {
    if value.trim().is_empty()
        || value.len() > MAX_NAME_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(format!(
            "audio_daw `{name}` must be a non-empty name of at most {MAX_NAME_BYTES} bytes without control characters"
        ));
    }
    Ok(())
}

fn daw_metadata(ws: &DawWorkspace) -> (Vec<DawTrackMeta>, Vec<(String, String)>) {
    let project = ws.project();
    let midi: BTreeMap<&str, usize> = project
        .midi_tracks()
        .map(|(name, notes)| (name, notes.len()))
        .collect();
    let tracks = project
        .strips()
        .map(|(name, strip)| DawTrackMeta {
            name: name.to_owned(),
            midi: midi.contains_key(name),
            pan: strip.pan,
            mute: strip.mute,
            gain_points: strip.gain.len(),
            notes: midi.get(name).copied().unwrap_or(0),
        })
        .collect();
    let inserts = project
        .inserts()
        .map(|(track, id)| (track.to_owned(), id.to_owned()))
        .collect();
    (tracks, inserts)
}

fn encode(
    pattern: &AudioPatternDoc,
    daw: Option<&DawWorkspace>,
    bounds: Bounds,
) -> Result<String, String> {
    pattern.validate()?;

    let tracks = (0..PATTERN_TRACKS)
        .map(|t| {
            let mut obj = BTreeMap::new();
            obj.insert(
                "name".into(),
                JsonValue::String(AudioPatternState::track_name(t).into()),
            );
            obj.insert(
                "steps".into(),
                JsonValue::String(
                    pattern.steps[t]
                        .iter()
                        .map(|&on| if on { '1' } else { '0' })
                        .collect(),
                ),
            );
            obj.insert("muted".into(), JsonValue::Bool(pattern.track_muted[t]));
            obj.insert(
                "gain".into(),
                JsonValue::Float(f64::from(pattern.track_gain[t])),
            );
            JsonValue::Object(obj)
        })
        .collect();
    let mut pattern_obj = BTreeMap::new();
    pattern_obj.insert("bpm".into(), JsonValue::Float(f64::from(pattern.bpm)));
    pattern_obj.insert(
        "stereo_export".into(),
        JsonValue::Bool(pattern.stereo_export),
    );
    pattern_obj.insert(
        "master_fx".into(),
        JsonValue::String(pattern.master_fx.as_str().into()),
    );
    pattern_obj.insert(
        "selected_track".into(),
        JsonValue::Int(pattern.selected_track as i64),
    );
    pattern_obj.insert("tracks".into(), JsonValue::Array(tracks));

    let daw_val = match daw {
        None => JsonValue::Null,
        Some(ws) => encode_daw(ws, bounds.project)?,
    };

    let mut root = BTreeMap::new();
    root.insert("format".into(), JsonValue::String(FORMAT_TAG.into()));
    root.insert("version".into(), JsonValue::Int(FORMAT_VERSION as i64));
    root.insert(
        "sample_rate".into(),
        JsonValue::Int(i64::from(DAW_SAMPLE_RATE)),
    );
    root.insert("pattern".into(), JsonValue::Object(pattern_obj));
    root.insert("daw_v2".into(), daw_val);

    let encoded = to_json_canonical(&JsonValue::Object(root))
        .map_err(|e| format!("failed to encode audio_daw JSON: {e}"))?;
    check_payload(encoded.len(), bounds)?;
    Ok(encoded)
}

fn encode_daw(ws: &DawWorkspace, max_bytes: usize) -> Result<JsonValue, String> {
    if ws.format() != Format::V2 {
        return Err("audio_daw only persists DAW v2 (BSDAW2LE) workspaces".into());
    }
    validate_bpm(ws.bpm(), "daw_v2.bpm")?;
    let bytes = ws.save_daw_bytes()?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "audio_daw DAW v2 project ({} bytes) exceeds embeddable limit ({max_bytes} bytes); \
             shorten audio takes or save them with the DAW's own .daw file",
            bytes.len()
        ));
    }
    let (tracks, inserts) = daw_metadata(ws);
    if tracks.len() > MAX_DAW_TRACKS || inserts.len() > MAX_DAW_INSERTS {
        return Err(format!(
            "audio_daw DAW v2 has {} tracks / {} inserts (limits {MAX_DAW_TRACKS} / {MAX_DAW_INSERTS})",
            tracks.len(),
            inserts.len()
        ));
    }
    let tracks = tracks
        .into_iter()
        .map(|t| {
            validate_name(&t.name, "daw_v2.tracks[].name")?;
            if !t.pan.is_finite() {
                return Err(format!(
                    "audio_daw DAW v2 track `{}` pan is not finite",
                    t.name
                ));
            }
            let mut obj = BTreeMap::new();
            obj.insert("name".into(), JsonValue::String(t.name));
            obj.insert(
                "kind".into(),
                JsonValue::String(if t.midi { "midi" } else { "audio" }.into()),
            );
            obj.insert("pan".into(), JsonValue::Float(t.pan));
            obj.insert("mute".into(), JsonValue::Bool(t.mute));
            obj.insert("gain_points".into(), JsonValue::Int(t.gain_points as i64));
            obj.insert("notes".into(), JsonValue::Int(t.notes as i64));
            Ok(JsonValue::Object(obj))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let inserts = inserts
        .into_iter()
        .map(|(track, id)| {
            let mut obj = BTreeMap::new();
            obj.insert("track".into(), JsonValue::String(track));
            obj.insert("plugin_id".into(), JsonValue::String(id));
            JsonValue::Object(obj)
        })
        .collect();

    let mut obj = BTreeMap::new();
    obj.insert("bpm".into(), JsonValue::Float(ws.bpm()));
    obj.insert(
        "project_hex".into(),
        JsonValue::String(bytes_to_hex(&bytes)),
    );
    obj.insert("tracks".into(), JsonValue::Array(tracks));
    obj.insert("inserts".into(), JsonValue::Array(inserts));
    Ok(JsonValue::Object(obj))
}

fn require_exact_object<'a>(
    val: &'a JsonValue,
    expected_keys: &[&str],
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    let map = val
        .as_object()
        .ok_or_else(|| format!("audio_daw `{context}` must be a JSON object"))?;
    for &key in expected_keys {
        if !map.contains_key(key) {
            return Err(format!(
                "audio_daw `{context}` missing required field `{key}`"
            ));
        }
    }
    if let Some(key) = map.keys().find(|k| !expected_keys.contains(&k.as_str())) {
        return Err(format!(
            "audio_daw `{context}` contains unknown field `{key}`"
        ));
    }
    Ok(map)
}

fn require_str<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<&'a str, String> {
    map.get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("audio_daw `{context}.{key}` must be a string"))
}

fn require_bool(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<bool, String> {
    map.get(key)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| format!("audio_daw `{context}.{key}` must be a boolean"))
}

/// Requires a finite JSON number. `as_f64` already rejects non-finite floats;
/// the explicit check keeps the guarantee local.
fn require_f64(map: &BTreeMap<String, JsonValue>, key: &str, context: &str) -> Result<f64, String> {
    let value = map
        .get(key)
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| format!("audio_daw `{context}.{key}` must be a finite number"))?;
    if !value.is_finite() {
        return Err(format!(
            "audio_daw `{context}.{key}` must be a finite number"
        ));
    }
    Ok(value)
}

fn require_usize(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    max: usize,
    context: &str,
) -> Result<usize, String> {
    let raw = map
        .get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("audio_daw `{context}.{key}` must be a non-negative integer"))?;
    usize::try_from(raw)
        .ok()
        .filter(|&v| v <= max)
        .ok_or_else(|| format!("audio_daw `{context}.{key}` value {raw} exceeds limit {max}"))
}

fn require_array<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<&'a [JsonValue], String> {
    map.get(key)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("audio_daw `{context}.{key}` must be an array"))
}

/// Converts a validated in-range `f64` to `f32`, requiring exact representation
/// so a captured `f32` round-trips bit-for-bit and no precision is silently lost.
fn exact_f32(value: f64, name: &str) -> Result<f32, String> {
    let narrowed = value as f32;
    if f64::from(narrowed) != value {
        return Err(format!(
            "audio_daw `{name}` {value} is not representable as f32"
        ));
    }
    Ok(narrowed)
}

fn parse_pattern(val: &JsonValue) -> Result<AudioPatternDoc, String> {
    let map = require_exact_object(val, PATTERN_KEYS, "pattern")?;
    let bpm = require_f64(map, "bpm", "pattern")?;
    validate_bpm(bpm, "pattern.bpm")?;
    let bpm = exact_f32(bpm, "pattern.bpm")?;
    let stereo_export = require_bool(map, "stereo_export", "pattern")?;
    let master_fx = parse_master_fx(require_str(map, "master_fx", "pattern")?)?;
    let selected_track = require_usize(map, "selected_track", PATTERN_TRACKS - 1, "pattern")?;

    let tracks = require_array(map, "tracks", "pattern")?;
    if tracks.len() != PATTERN_TRACKS {
        return Err(format!(
            "audio_daw pattern track count {} does not match expected {PATTERN_TRACKS}",
            tracks.len()
        ));
    }
    let mut steps = [[false; PATTERN_STEPS]; PATTERN_TRACKS];
    let mut track_muted = [false; PATTERN_TRACKS];
    let mut track_gain = [0.0_f32; PATTERN_TRACKS];
    for (t, item) in tracks.iter().enumerate() {
        let ctx = format!("pattern.tracks[{t}]");
        let track = require_exact_object(item, PATTERN_TRACK_KEYS, &ctx)?;
        let name = require_str(track, "name", &ctx)?;
        validate_name(name, &format!("{ctx}.name"))?;
        let expected = AudioPatternState::track_name(t);
        if name != expected {
            return Err(format!(
                "audio_daw `{ctx}.name` is `{name}` (expected `{expected}`)"
            ));
        }
        let raw_steps = require_str(track, "steps", &ctx)?;
        if raw_steps.len() != PATTERN_STEPS {
            return Err(format!(
                "audio_daw `{ctx}.steps` length {} does not match {PATTERN_STEPS}",
                raw_steps.len()
            ));
        }
        for (s, b) in raw_steps.bytes().enumerate() {
            steps[t][s] = match b {
                b'0' => false,
                b'1' => true,
                _ => {
                    return Err(format!(
                        "audio_daw `{ctx}.steps` has invalid character at index {s}"
                    ));
                }
            };
        }
        track_muted[t] = require_bool(track, "muted", &ctx)?;
        let gain = require_f64(track, "gain", &ctx)?;
        if !(0.0..=f64::from(MAX_TRACK_GAIN)).contains(&gain) {
            return Err(format!(
                "audio_daw `{ctx}.gain` {gain} out of range 0..={MAX_TRACK_GAIN}"
            ));
        }
        track_gain[t] = exact_f32(gain, &format!("{ctx}.gain"))?;
    }

    let pattern = AudioPatternDoc {
        bpm,
        stereo_export,
        steps,
        track_muted,
        track_gain,
        selected_track,
        master_fx,
    };
    pattern.validate()?;
    Ok(pattern)
}

/// Strict exact-match master FX parse (unlike [`AudioMasterFx::parse`], which
/// trims and lowercases user input).
fn parse_master_fx(raw: &str) -> Result<AudioMasterFx, String> {
    [
        AudioMasterFx::Clean,
        AudioMasterFx::WarmDrive,
        AudioMasterFx::LowPass,
    ]
    .into_iter()
    .find(|fx| fx.as_str() == raw)
    .ok_or_else(|| format!("audio_daw unknown `pattern.master_fx` `{raw}`"))
}

pub(crate) fn decode_hex(raw: &str) -> Result<Vec<u8>, String> {
    if raw.is_empty() || !raw.len().is_multiple_of(2) {
        return Err("audio_daw `daw_v2.project_hex` must be non-empty even-length hex".into());
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        _ => Err("audio_daw `daw_v2.project_hex` must be lowercase hex".to_string()),
    };
    raw.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[hi, lo]| Ok((nibble(hi)? << 4) | nibble(lo)?))
        .collect()
}

fn parse_daw(val: &JsonValue) -> Result<PreparedDawV2, String> {
    let map = require_exact_object(val, DAW_KEYS, "daw_v2")?;
    let bpm = require_f64(map, "bpm", "daw_v2")?;
    validate_bpm(bpm, "daw_v2.bpm")?;

    let tracks_arr = require_array(map, "tracks", "daw_v2")?;
    if tracks_arr.len() > MAX_DAW_TRACKS {
        return Err(format!(
            "audio_daw DAW v2 track count {} exceeds limit {MAX_DAW_TRACKS}",
            tracks_arr.len()
        ));
    }
    let mut tracks = Vec::with_capacity(tracks_arr.len());
    let mut names = BTreeSet::new();
    for (idx, item) in tracks_arr.iter().enumerate() {
        let ctx = format!("daw_v2.tracks[{idx}]");
        let track = require_exact_object(item, DAW_TRACK_KEYS, &ctx)?;
        let name = require_str(track, "name", &ctx)?;
        validate_name(name, &format!("{ctx}.name"))?;
        if !names.insert(name) {
            return Err(format!("audio_daw duplicate DAW v2 track name `{name}`"));
        }
        let midi = match require_str(track, "kind", &ctx)? {
            "audio" => false,
            "midi" => true,
            other => return Err(format!("audio_daw `{ctx}.kind` unknown `{other}`")),
        };
        let pan = require_f64(track, "pan", &ctx)?;
        if !(-1.0..=1.0).contains(&pan) {
            return Err(format!("audio_daw `{ctx}.pan` {pan} out of range -1..=1"));
        }
        let mute = require_bool(track, "mute", &ctx)?;
        let gain_points = require_usize(track, "gain_points", MAX_LANE_POINTS, &ctx)?;
        let notes = require_usize(track, "notes", MAX_NOTES, &ctx)?;
        if !midi && notes != 0 {
            return Err(format!("audio_daw `{ctx}` audio track cannot have notes"));
        }
        tracks.push(DawTrackMeta {
            name: name.to_owned(),
            midi,
            pan,
            mute,
            gain_points,
            notes,
        });
    }

    let inserts_arr = require_array(map, "inserts", "daw_v2")?;
    if inserts_arr.len() > MAX_DAW_INSERTS {
        return Err(format!(
            "audio_daw DAW v2 insert count {} exceeds limit {MAX_DAW_INSERTS}",
            inserts_arr.len()
        ));
    }
    let mut inserts = Vec::with_capacity(inserts_arr.len());
    for (idx, item) in inserts_arr.iter().enumerate() {
        let ctx = format!("daw_v2.inserts[{idx}]");
        let insert = require_exact_object(item, DAW_INSERT_KEYS, &ctx)?;
        let track = require_str(insert, "track", &ctx)?;
        validate_name(track, &format!("{ctx}.track"))?;
        let id = require_str(insert, "plugin_id", &ctx)?;
        if id.trim().is_empty()
            || id.len() > MAX_PLUGIN_ID_BYTES
            || id.chars().any(char::is_control)
        {
            return Err(format!(
                "audio_daw `{ctx}.plugin_id` must be non-empty, at most {MAX_PLUGIN_ID_BYTES} bytes, without control characters"
            ));
        }
        inserts.push((track.to_owned(), id.to_owned()));
    }

    let project_bytes = decode_hex(require_str(map, "project_hex", "daw_v2")?)?;
    let mut workspace = DawWorkspace::new(1.0)?;
    let format = workspace
        .load_daw_bytes(&project_bytes)
        .map_err(|e| format!("invalid audio_daw DAW v2 project: {e}"))?;
    if format != Format::V2 {
        return Err("audio_daw DAW v2 project is not BSDAW2LE (v2)".into());
    }
    workspace.set_bpm(bpm)?;
    // Byte-faithful check: the embedded project must already be canonical.
    if workspace.save_daw_bytes()? != project_bytes {
        return Err("audio_daw DAW v2 project bytes are not canonical".into());
    }
    let (actual_tracks, actual_inserts) = daw_metadata(&workspace);
    if actual_tracks != tracks {
        return Err("audio_daw DAW v2 track metadata does not match the project".into());
    }
    if actual_inserts != inserts {
        return Err("audio_daw DAW v2 insert metadata does not match the project".into());
    }
    Ok(PreparedDawV2 {
        workspace,
        project_bytes,
        tracks,
        inserts,
    })
}

#[cfg(test)]
mod tests;
