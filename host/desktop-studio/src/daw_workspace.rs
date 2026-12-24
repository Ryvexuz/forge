//! Live Audio Studio DAW v2 workspace (`GAP2-05`, Node 4.7).
//!
//! Wires `daw::Project::new_v2` (MIDI clip authoring, Linux `.clap`/`.so` plugin
//! discovery + per-track insert chains, `audio-device` capture recording, live
//! `Transport::play` over `DeviceSink`, stem/master WAV bounce, and byte-faithful
//! `.daw` v2 persistence) into Audio Studio UI and script/CLI workflows while
//! leaving legacy `audio_mix.rs` 100% untouched.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use asset_db::{AssetDb, AssetKind};
use audio_device::backend::{Inventory, enumerate_devices};
use audio_dsp::plugin::{
    ClapPluginInstance, ParamInfo, PluginIdentity, discover_clap_plugins, discover_clap_plugins_in,
};
use audio_dsp::sink::NullSink;
use daw::MidiClip;
use daw::project::{Bounce, Bus, Event, Format, Note, Point, Project, Strip, TrackSend};
use daw::transport::Transport;
use foundation::undo::UndoError;
use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::limits::DecodeLimits;
use timeline::time::Time;

use crate::{
    DesktopStudioApp,
    background_jobs::BackgroundComputePool,
    daw_io::{
        self, BounceJob, BounceSource, BounceState, CapturedTake, ExportTarget, RecordReport,
        RecordState, Recorder, ResampledImportReport,
    },
    modes_ui::{UiRect, draw_button},
    studio_shell::{StudioId, StudioMode},
    viewport::{StudioFramebuffer, rgb},
};

/// Fixed DAW project sample rate (48 kHz stereo PCM16, matching `daw::project`).
pub const DAW_SAMPLE_RATE: u32 = 48_000;
/// Default streaming block size in stereo frames for live/offline transport.
pub const DEFAULT_BLOCK_FRAMES: usize = 512;
/// Default maximum undo steps retained by DAW edit history.
pub const DEFAULT_DAW_UNDO_CAPACITY: usize = 128;
/// Default hard memory budget retained by DAW undo/redo history (64 MiB).
pub const DEFAULT_DAW_UNDO_MEMORY_BUDGET_BYTES: usize = 64 * 1024 * 1024;
/// Maximum `.daw` v2 file size accepted from disk (matching `daw::project::storage`).
const MAX_DAW_V2_BYTES: u64 = 160 * 1024 * 1024;
/// Longest take a v2 song can hold (10 minutes, matching `daw::project`).
const MAX_TAKE_FRAMES: usize = 600 * DAW_SAMPLE_RATE as usize;
/// Song frames times tracks a v2 song can hold (matching `daw::project`).
const MAX_SONG_TRACK_FRAMES: usize = 32_000_000;
/// Highest strip gain a song can hold (matching `daw::project`), about +12 dB.
const MAX_STRIP_GAIN: f64 = 4.0;
/// Strip gain change per button press.
const GAIN_STEP_DB: f64 = 3.0;
/// The gain buttons treat anything quieter as silence.
const MIN_GAIN_DB: f64 = -60.0;
/// Largest WAV file read from disk: a full-length 32-bit stereo take plus metadata.
const MAX_WAV_BYTES: u64 = MAX_TAKE_FRAMES as u64 * 8 + 1024 * 1024;
/// Frames handed to the audio device per write during song playback (~43 ms).
const SONG_CHUNK_FRAMES: usize = 2_048;
/// How often the playback thread refills the device and checks for a stop request.
const SONG_POLL: Duration = Duration::from_millis(5);
/// Playback fails when the device accepts no audio for this long.
const SONG_STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Bound on draining the last queued audio after the song end.
const SONG_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(target_os = "linux")]
const MAX_DISCOVERY_DEPTH: usize = 8;

static SAFE_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);
static AUDIO_BUFFER_SEQ: AtomicU64 = AtomicU64::new(1);

/// Immutable, reference-counted 48 kHz stereo PCM16 sample buffer shared across
/// the live DAW arrangement and undo/redo history without deep-copying audio
/// samples on every edit step.
#[derive(Debug, Clone)]
pub struct AudioSampleBuffer {
    id: u64,
    frames: Arc<[[i16; 2]]>,
}

impl AudioSampleBuffer {
    /// Wraps an owned vector of stereo PCM16 frames in an immutable shared handle.
    #[must_use]
    pub fn from_frames(frames: Vec<[i16; 2]>) -> Self {
        let id = AUDIO_BUFFER_SEQ.fetch_add(1, Ordering::Relaxed);
        Self {
            id,
            frames: Arc::from(frames),
        }
    }

    /// Copies a slice once into a new immutable shared buffer handle.
    #[must_use]
    pub fn from_slice(frames: &[[i16; 2]]) -> Self {
        Self::from_frames(frames.to_vec())
    }

    /// Monotonically unique handle identifier for deduplicating shared buffers.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Borrowed stereo 48 kHz PCM16 frames.
    #[must_use]
    pub fn frames(&self) -> &[[i16; 2]] {
        &self.frames
    }

    /// Number of stereo frames in this buffer.
    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Payload size in bytes (`frame_count() * 4`).
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.frames.len() * std::mem::size_of::<[i16; 2]>()
    }

    /// Current `Arc` strong reference count for the underlying sample allocation.
    #[must_use]
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.frames)
    }

    /// Raw pointer to the underlying sample slice (for zero-copy sharing checks).
    #[must_use]
    pub fn as_ptr(&self) -> *const [i16; 2] {
        self.frames.as_ptr()
    }

    /// Returns `true` when both handles point to the exact same `Arc` allocation.
    #[must_use]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.frames, &other.frames)
    }

    /// Applies `(offset_frames, slice)` overlays, mutating in place when uniquely
    /// owned or copy-on-write when shared with history or external callers.
    fn apply_overlays(&mut self, overlays: &[(usize, AudioSampleBuffer)]) {
        if overlays.is_empty() {
            return;
        }
        if let Some(frames) = Arc::get_mut(&mut self.frames) {
            for (p_off, p_buf) in overlays {
                let p_end = (*p_off + p_buf.frame_count()).min(frames.len());
                if *p_off < p_end {
                    let len = p_end - *p_off;
                    frames[*p_off..p_end].copy_from_slice(&p_buf.frames()[..len]);
                }
            }
            self.id = AUDIO_BUFFER_SEQ.fetch_add(1, Ordering::Relaxed);
        } else {
            let mut frames = self.frames.to_vec();
            for (p_off, p_buf) in overlays {
                let p_end = (*p_off + p_buf.frame_count()).min(frames.len());
                if *p_off < p_end {
                    let len = p_end - *p_off;
                    frames[*p_off..p_end].copy_from_slice(&p_buf.frames()[..len]);
                }
            }
            *self = Self::from_frames(frames);
        }
    }
}

/// Timeline placement and trim metadata for one audio take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakePlacement {
    pub start: Time,
    pub source_in: Time,
    pub length: Time,
    pub frames: usize,
}

/// Memory accounting snapshot for bounded DAW undo/redo history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DawUndoMemoryStats {
    /// Total accounted history bytes (`audio_bytes + metadata_bytes`).
    pub total_bytes: usize,
    /// Deduplicated bytes of unique [`AudioSampleBuffer`]s referenced by history.
    pub audio_bytes: usize,
    /// Metadata bytes (channel strips, MIDI notes, clip placements, insert state, overhead).
    pub metadata_bytes: usize,
    /// Number of distinct [`AudioSampleBuffer`] allocations referenced by history.
    pub shared_buffer_count: usize,
    /// Configured hard memory budget in bytes.
    pub budget_bytes: usize,
    /// Total undo entries evicted due to step capacity or memory budget limits.
    pub dropped_entries: u64,
    /// Entries evicted specifically to satisfy `budget_bytes`.
    pub memory_evictions: u64,
}

/// Converts a sample count at 48 kHz into a timeline [`Time`].
pub fn samples_to_time(frames: i64) -> Result<Time, String> {
    Time::from_samples(frames, i64::from(DAW_SAMPLE_RATE))
        .map_err(|_| format!("invalid sample frame count {frames}"))
}

/// Converts seconds into a 48 kHz sample-exact timeline [`Time`].
pub fn seconds_to_time(seconds: f64) -> Result<Time, String> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(format!("invalid time in seconds: {seconds}"));
    }
    let frames = (seconds * f64::from(DAW_SAMPLE_RATE)).round() as i64;
    samples_to_time(frames)
}

/// Discovered and probed CLAP plugin entry cached in the workspace catalog.
///
/// Binary paths are kept only in runtime workspace memory and never persisted
/// inside `.daw` project files (preserving `daw::Project`'s security boundary).
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredClapPlugin {
    pub path: PathBuf,
    pub identity: PluginIdentity,
    pub params: Vec<ParamInfo>,
}

/// Report from a live `DeviceSink` or offline `NullSink` transport playback run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePlayReport {
    pub blocks: u64,
    pub frames: u64,
    pub xruns: u64,
    pub driver: String,
    pub ring_underflows: u64,
    pub clean_continuity: bool,
}

/// What a WAV import placed on the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavImportReport {
    pub track: String,
    pub frames: usize,
    pub source_channels: u16,
    pub source_format: AudioSampleFormat,
    /// True when the song was lengthened so the whole take fits.
    pub extended_song: bool,
}

/// State of non-blocking song playback.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SongState {
    #[default]
    Idle,
    /// Rendering the song or opening the audio device on the playback thread.
    Starting,
    Playing,
    /// Reached the song end.
    Finished,
    Stopped,
    /// Rendering or audio output failed, for example without an audio device.
    Failed(String),
}

impl SongState {
    /// True from the start request until the song ends, stops or fails.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Starting | Self::Playing)
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Playing => "playing",
            Self::Finished => "finished",
            Self::Stopped => "stopped",
            Self::Failed(_) => "failed",
        }
    }
}

/// Summary of WAV stems, master WAV, and optional `.daw` v2 project written to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BounceExportSummary {
    pub dir: PathBuf,
    pub master_path: PathBuf,
    pub stem_paths: Vec<(String, PathBuf)>,
    pub daw_path: Option<PathBuf>,
    pub master_bytes: usize,
}

/// Lightweight UI summary stored on `StudioInteractiveState` (`Debug + Clone + Default`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DawUiSummary {
    pub active: bool,
    pub track_count: usize,
    pub midi_track_count: usize,
    pub insert_count: usize,
    pub discovered_plugins: usize,
    pub last_blocks: u64,
    pub last_xruns: u64,
    pub last_master_bytes: usize,
    pub last_driver: String,
}

/// Interactive UI actions for the Live DAW v2 Workspace overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DawAction {
    Open,
    Close,
    AddDemoTake,
    AddMidiClip,
    ScanPlugins,
    Bounce,
    PlayLive,
    PlayOffline,
    SelectNextTrack,
    ToggleMasterMute,
    /// Starts recording at the playhead, or stops and keeps the take.
    ToggleRecord,
    /// Writes the master and stem WAVs in the background.
    ExportWavs,
    ToggleTrackMute,
    TrackGainDown,
    TrackGainUp,
    Undo,
    Redo,
}

const BTN_ADD_TAKE: UiRect = UiRect::new(32, 224, 134, 26);
const BTN_ADD_MIDI: UiRect = UiRect::new(174, 224, 134, 26);
const BTN_SCAN_CLAP: UiRect = UiRect::new(32, 258, 134, 26);
const BTN_NEXT_TRK: UiRect = UiRect::new(174, 258, 134, 26);
const BTN_BOUNCE: UiRect = UiRect::new(32, 292, 134, 28);
const BTN_PLAY_LIVE: UiRect = UiRect::new(174, 292, 134, 28);
const BTN_PLAY_NULL: UiRect = UiRect::new(32, 328, 134, 26);
const BTN_MASTER_MUTE: UiRect = UiRect::new(174, 328, 134, 26);
const BTN_CLOSE: UiRect = UiRect::new(32, 372, 276, 30);
const BTN_RECORD: UiRect = UiRect::new(32, 492, 134, 26);
const BTN_EXPORT: UiRect = UiRect::new(174, 492, 134, 26);
const BTN_TRACK_MUTE: UiRect = UiRect::new(32, 526, 134, 26);
const BTN_GAIN_DOWN: UiRect = UiRect::new(174, 526, 63, 26);
const BTN_GAIN_UP: UiRect = UiRect::new(245, 526, 63, 26);

pub(super) fn hit(x: i32, y: i32) -> Option<DawAction> {
    for (rect, action) in [
        (BTN_ADD_TAKE, DawAction::AddDemoTake),
        (BTN_ADD_MIDI, DawAction::AddMidiClip),
        (BTN_SCAN_CLAP, DawAction::ScanPlugins),
        (BTN_NEXT_TRK, DawAction::SelectNextTrack),
        (BTN_BOUNCE, DawAction::Bounce),
        (BTN_PLAY_LIVE, DawAction::PlayLive),
        (BTN_PLAY_NULL, DawAction::PlayOffline),
        (BTN_MASTER_MUTE, DawAction::ToggleMasterMute),
        (BTN_CLOSE, DawAction::Close),
        (BTN_RECORD, DawAction::ToggleRecord),
        (BTN_EXPORT, DawAction::ExportWavs),
        (BTN_TRACK_MUTE, DawAction::ToggleTrackMute),
        (BTN_GAIN_DOWN, DawAction::TrackGainDown),
        (BTN_GAIN_UP, DawAction::TrackGainUp),
    ] {
        if rect.contains(x, y) {
            return Some(action);
        }
    }
    None
}

/// Non-destructive audio storage for a take: an immutable shared base buffer
/// plus any punch overlays `(offset_frames, slice)`. Neither the base buffer nor
/// any overlay slice is ever mutated or deep-copied across edit steps.
#[derive(Debug, Clone)]
struct LayeredTakeAudio {
    base: AudioSampleBuffer,
    punches: Vec<(usize, AudioSampleBuffer)>,
}

impl LayeredTakeAudio {
    fn new(base: AudioSampleBuffer) -> Self {
        Self {
            base,
            punches: Vec::new(),
        }
    }

    fn frame_count(&self) -> usize {
        self.base.frame_count()
    }

    fn read_slice(&self, offset: usize, len: usize) -> Vec<[i16; 2]> {
        let mut out = self.base.frames()[offset..offset + len].to_vec();
        let end = offset + len;
        for (p_off, p_buf) in &self.punches {
            let p_end = *p_off + p_buf.frame_count();
            let lo = offset.max(*p_off);
            let hi = end.min(p_end);
            if lo < hi {
                out[lo - offset..hi - offset]
                    .copy_from_slice(&p_buf.frames()[lo - *p_off..hi - *p_off]);
            }
        }
        out
    }

    fn write_le_bytes(&self, out: &mut Vec<u8>) {
        if self.punches.is_empty() {
            for frame in self.base.frames() {
                out.extend_from_slice(&frame[0].to_le_bytes());
                out.extend_from_slice(&frame[1].to_le_bytes());
            }
            return;
        }
        let mut frames = self.base.frames().to_vec();
        for (p_off, p_buf) in &self.punches {
            let p_end = (*p_off + p_buf.frame_count()).min(frames.len());
            if *p_off < p_end {
                let len = p_end - *p_off;
                frames[*p_off..p_end].copy_from_slice(&p_buf.frames()[..len]);
            }
        }
        for frame in &frames {
            out.extend_from_slice(&frame[0].to_le_bytes());
            out.extend_from_slice(&frame[1].to_le_bytes());
        }
    }

    fn collect_buffers(&self, map: &mut BTreeMap<u64, usize>) {
        map.entry(self.base.id())
            .or_insert_with(|| self.base.byte_len());
        for (_, buf) in &self.punches {
            map.entry(buf.id()).or_insert_with(|| buf.byte_len());
        }
    }

    fn metadata_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.punches.len() * std::mem::size_of::<(usize, AudioSampleBuffer)>()
    }

    fn punch_overlay_bytes(&self) -> usize {
        self.punches.iter().map(|(_, buf)| buf.byte_len()).sum()
    }

    fn flatten_prefix(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let count = count.min(self.punches.len());
        self.base.apply_overlays(&self.punches[..count]);
        self.punches.drain(..count);
    }
}

#[derive(Debug, Clone)]
struct DawTakeRecord {
    name: String,
    start: Time,
    source_in: Time,
    length: Time,
    strip: Strip,
    audio: LayeredTakeAudio,
}

impl DawTakeRecord {
    fn placement(&self) -> TakePlacement {
        TakePlacement {
            start: self.start,
            source_in: self.source_in,
            length: self.length,
            frames: self.audio.frame_count(),
        }
    }

    fn metadata_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.name.len()
            + strip_heap_bytes(&self.strip)
            + self.audio.metadata_bytes()
    }
}

#[derive(Debug, Clone)]
struct DawMidiRecord {
    name: String,
    strip: Strip,
    notes: Vec<Note>,
}

impl DawMidiRecord {
    fn metadata_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.name.len()
            + strip_heap_bytes(&self.strip)
            + self.notes.len() * std::mem::size_of::<Note>()
    }
}

#[derive(Debug, Clone)]
struct DawInsertRecord {
    track: String,
    id: String,
    version: String,
    events: Vec<Event>,
    state: Arc<[u8]>,
}

impl DawInsertRecord {
    fn metadata_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.track.len()
            + self.id.len()
            + self.version.len()
            + self.events.len() * std::mem::size_of::<Event>()
            + self.state.len()
    }
}

#[derive(Debug, Clone)]
struct DawArrangement {
    format: Format,
    duration: Time,
    master_gain: f64,
    master_mute: bool,
    takes: Vec<DawTakeRecord>,
    midi_tracks: Vec<DawMidiRecord>,
    inserts: Vec<DawInsertRecord>,
    aux_buses: Vec<Bus>,
    track_sends: Vec<TrackSend>,
}

impl DawArrangement {
    fn new_v2(duration: Time) -> Self {
        Self {
            format: Format::V2,
            duration,
            master_gain: 1.0,
            master_mute: false,
            takes: Vec::new(),
            midi_tracks: Vec::new(),
            inserts: Vec::new(),
            aux_buses: Vec::new(),
            track_sends: Vec::new(),
        }
    }

    fn take_index(&self, name: &str) -> Option<usize> {
        self.takes.iter().position(|t| t.name == name)
    }

    fn midi_index(&self, name: &str) -> Option<usize> {
        self.midi_tracks.iter().position(|m| m.name == name)
    }

    fn set_strip(&mut self, name: &str, strip: Strip) -> Result<(), String> {
        if let Some(i) = self.take_index(name) {
            self.takes[i].strip = strip;
            return Ok(());
        }
        if let Some(i) = self.midi_index(name) {
            self.midi_tracks[i].strip = strip;
            return Ok(());
        }
        Err(format!("no track named '{name}'"))
    }
}

#[derive(Debug, Clone)]
enum DawEditStep {
    AddTake {
        index: usize,
        take: DawTakeRecord,
        old_duration: Time,
        new_duration: Time,
    },
    RemoveTake {
        index: usize,
        take: DawTakeRecord,
        removed_inserts: Vec<(usize, DawInsertRecord)>,
        removed_sends: Vec<(usize, TrackSend)>,
    },
    PlaceTake {
        name: String,
        before: TakePlacement,
        after: TakePlacement,
    },
    PunchTake {
        name: String,
        at: Time,
        offset_frames: usize,
        before_slice: AudioSampleBuffer,
        after_slice: AudioSampleBuffer,
    },
    AddMidiTrack {
        index: usize,
        track: DawMidiRecord,
    },
    SetMidiNotes {
        name: String,
        before: Vec<Note>,
        after: Vec<Note>,
    },
    RemoveMidiTrack {
        index: usize,
        track: DawMidiRecord,
        removed_inserts: Vec<(usize, DawInsertRecord)>,
        removed_sends: Vec<(usize, TrackSend)>,
    },
    SetStrip {
        name: String,
        before: Strip,
        after: Strip,
    },
    SetMaster {
        before_gain: f64,
        before_mute: bool,
        after_gain: f64,
        after_mute: bool,
    },
    SetDuration {
        before: Time,
        after: Time,
    },
    PushInsert {
        index: usize,
        insert: DawInsertRecord,
    },
    DetachInserts {
        removed: Vec<DawInsertRecord>,
    },
    Group {
        label: String,
        steps: Vec<DawEditStep>,
    },
}

impl DawEditStep {
    fn collect_memory(&self, buffers: &mut BTreeMap<u64, usize>, metadata: &mut usize) {
        *metadata = metadata.saturating_add(std::mem::size_of::<Self>());
        match self {
            Self::AddTake { take, .. } => {
                take.audio.collect_buffers(buffers);
                *metadata = metadata.saturating_add(take.metadata_bytes());
            }
            Self::RemoveTake {
                take,
                removed_inserts,
                removed_sends,
                ..
            } => {
                take.audio.collect_buffers(buffers);
                *metadata = metadata.saturating_add(take.metadata_bytes());
                for (_, ins) in removed_inserts {
                    *metadata = metadata.saturating_add(ins.metadata_bytes());
                }
                for (_, send) in removed_sends {
                    *metadata = metadata.saturating_add(track_send_bytes(send));
                }
            }
            Self::PlaceTake { name, .. } => {
                *metadata = metadata.saturating_add(name.len());
            }
            Self::PunchTake {
                name,
                before_slice,
                after_slice,
                ..
            } => {
                *metadata = metadata.saturating_add(name.len());
                buffers
                    .entry(before_slice.id())
                    .or_insert_with(|| before_slice.byte_len());
                buffers
                    .entry(after_slice.id())
                    .or_insert_with(|| after_slice.byte_len());
            }
            Self::AddMidiTrack { track, .. } => {
                *metadata = metadata.saturating_add(track.metadata_bytes());
            }
            Self::SetMidiNotes {
                name,
                before,
                after,
            } => {
                *metadata = metadata.saturating_add(
                    name.len() + (before.len() + after.len()) * std::mem::size_of::<Note>(),
                );
            }
            Self::RemoveMidiTrack {
                track,
                removed_inserts,
                removed_sends,
                ..
            } => {
                *metadata = metadata.saturating_add(track.metadata_bytes());
                for (_, ins) in removed_inserts {
                    *metadata = metadata.saturating_add(ins.metadata_bytes());
                }
                for (_, send) in removed_sends {
                    *metadata = metadata.saturating_add(track_send_bytes(send));
                }
            }
            Self::SetStrip {
                name,
                before,
                after,
            } => {
                *metadata = metadata.saturating_add(
                    name.len() + strip_heap_bytes(before) + strip_heap_bytes(after),
                );
            }
            Self::SetMaster { .. } | Self::SetDuration { .. } => {}
            Self::PushInsert { insert, .. } => {
                *metadata = metadata.saturating_add(insert.metadata_bytes());
            }
            Self::DetachInserts { removed } => {
                for ins in removed {
                    *metadata = metadata.saturating_add(ins.metadata_bytes());
                }
            }
            Self::Group { label, steps } => {
                *metadata = metadata.saturating_add(label.len());
                for step in steps {
                    step.collect_memory(buffers, metadata);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DawSavePoint {
    None,
    AtPos(u64),
    InOpenGroup { base_pos: u64, group_edits: usize },
}

#[derive(Debug)]
struct ActiveDawGroup {
    label: String,
    steps: Vec<DawEditStep>,
}

#[derive(Debug)]
struct DawUndoHistory {
    capacity: usize,
    memory_budget_bytes: usize,
    undo_stack: VecDeque<DawEditStep>,
    redo_stack: Vec<DawEditStep>,
    dropped: u64,
    memory_evictions: u64,
    save_point: DawSavePoint,
    active_group: Option<ActiveDawGroup>,
}

impl Default for DawUndoHistory {
    fn default() -> Self {
        Self::new(
            DEFAULT_DAW_UNDO_CAPACITY,
            DEFAULT_DAW_UNDO_MEMORY_BUDGET_BYTES,
        )
        .expect("default DAW undo limits must be valid")
    }
}

impl DawUndoHistory {
    fn new(capacity: usize, memory_budget_bytes: usize) -> Result<Self, String> {
        if capacity == 0 {
            return Err(UndoError::InvalidCapacity.to_string());
        }
        if memory_budget_bytes == 0 {
            return Err("DAW undo memory budget must be at least 1 byte".into());
        }
        Ok(Self {
            capacity,
            memory_budget_bytes,
            undo_stack: VecDeque::with_capacity(capacity.min(256)),
            redo_stack: Vec::new(),
            dropped: 0,
            memory_evictions: 0,
            save_point: DawSavePoint::AtPos(0),
            active_group: None,
        })
    }

    fn logical_pos(&self) -> u64 {
        self.dropped + self.undo_stack.len() as u64
    }

    fn is_group_active(&self) -> bool {
        self.active_group.is_some()
    }

    fn can_undo(&self) -> bool {
        self.active_group.is_none() && !self.undo_stack.is_empty()
    }

    fn can_redo(&self) -> bool {
        self.active_group.is_none() && !self.redo_stack.is_empty()
    }

    fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    fn is_dirty(&self) -> bool {
        match (self.save_point, self.active_group.as_ref()) {
            (DawSavePoint::AtPos(saved), None) => saved != self.logical_pos(),
            (DawSavePoint::AtPos(saved), Some(grp)) if grp.steps.is_empty() => {
                saved != self.logical_pos()
            }
            (DawSavePoint::AtPos(_), Some(_)) => true,
            (
                DawSavePoint::InOpenGroup {
                    base_pos,
                    group_edits,
                },
                Some(grp),
            ) => base_pos != self.logical_pos() || group_edits != grp.steps.len(),
            (DawSavePoint::InOpenGroup { .. }, None) | (DawSavePoint::None, _) => true,
        }
    }

    fn mark_saved(&mut self) {
        self.save_point = match self.active_group.as_ref() {
            Some(grp) if !grp.steps.is_empty() => DawSavePoint::InOpenGroup {
                base_pos: self.logical_pos(),
                group_edits: grp.steps.len(),
            },
            _ => DawSavePoint::AtPos(self.logical_pos()),
        };
    }

    fn clear(&mut self, clean: bool) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.active_group = None;
        self.dropped = 0;
        self.memory_evictions = 0;
        self.save_point = if clean {
            DawSavePoint::AtPos(0)
        } else {
            DawSavePoint::None
        };
    }

    fn referenced_buffer_ids(&self) -> BTreeMap<u64, usize> {
        let mut buffers = BTreeMap::new();
        let mut metadata_bytes = 0usize;
        for step in &self.undo_stack {
            step.collect_memory(&mut buffers, &mut metadata_bytes);
        }
        for step in &self.redo_stack {
            step.collect_memory(&mut buffers, &mut metadata_bytes);
        }
        if let Some(grp) = &self.active_group {
            for step in &grp.steps {
                step.collect_memory(&mut buffers, &mut metadata_bytes);
            }
        }
        buffers
    }

    fn memory_stats(&self) -> DawUndoMemoryStats {
        let mut buffers = BTreeMap::new();
        let mut metadata_bytes = 0usize;
        for step in &self.undo_stack {
            step.collect_memory(&mut buffers, &mut metadata_bytes);
        }
        for step in &self.redo_stack {
            step.collect_memory(&mut buffers, &mut metadata_bytes);
        }
        if let Some(grp) = &self.active_group {
            metadata_bytes = metadata_bytes.saturating_add(grp.label.len());
            for step in &grp.steps {
                step.collect_memory(&mut buffers, &mut metadata_bytes);
            }
        }
        let audio_bytes: usize = buffers.values().copied().sum();
        DawUndoMemoryStats {
            total_bytes: audio_bytes.saturating_add(metadata_bytes),
            audio_bytes,
            metadata_bytes,
            shared_buffer_count: buffers.len(),
            budget_bytes: self.memory_budget_bytes,
            dropped_entries: self.dropped,
            memory_evictions: self.memory_evictions,
        }
    }

    fn record_step(&mut self, step: DawEditStep) {
        let before_pos = self.logical_pos();
        self.redo_stack.clear();
        if matches!(self.save_point, DawSavePoint::AtPos(saved) if before_pos < saved) {
            self.save_point = DawSavePoint::None;
        }
        if let Some(grp) = &mut self.active_group {
            grp.steps.push(step);
            return;
        }
        self.undo_stack.push_back(step);
        self.enforce_bounds();
    }

    fn begin_group(&mut self, label: impl Into<String>) -> Result<(), String> {
        if self.active_group.is_some() {
            return Err(UndoError::GroupAlreadyActive.to_string());
        }
        self.active_group = Some(ActiveDawGroup {
            label: label.into(),
            steps: Vec::new(),
        });
        Ok(())
    }

    fn commit_group(&mut self) -> Result<(), String> {
        let Some(grp) = self.active_group.take() else {
            return Err(UndoError::NoActiveGroup.to_string());
        };
        let committed_edits = grp.steps.len();
        if committed_edits > 0 {
            self.redo_stack.clear();
            self.undo_stack.push_back(DawEditStep::Group {
                label: grp.label,
                steps: grp.steps,
            });
            if let DawSavePoint::InOpenGroup {
                base_pos,
                group_edits,
            } = self.save_point
            {
                if group_edits == committed_edits && base_pos + 1 == self.logical_pos() {
                    self.save_point = DawSavePoint::AtPos(self.logical_pos());
                } else {
                    self.save_point = DawSavePoint::None;
                }
            }
            self.enforce_bounds();
        }
        Ok(())
    }

    fn take_group_for_abort(&mut self) -> Result<(ActiveDawGroup, DawSavePoint), String> {
        let Some(grp) = self.active_group.take() else {
            return Err(UndoError::NoActiveGroup.to_string());
        };
        let prev_save_point = self.save_point;
        if matches!(self.save_point, DawSavePoint::InOpenGroup { .. }) {
            self.save_point = DawSavePoint::None;
        }
        Ok((grp, prev_save_point))
    }

    fn restore_aborted_group(&mut self, grp: ActiveDawGroup, save_point: DawSavePoint) {
        self.active_group = Some(grp);
        self.save_point = save_point;
    }

    fn set_capacity(&mut self, capacity: usize) -> Result<(), String> {
        if capacity == 0 {
            return Err(UndoError::InvalidCapacity.to_string());
        }
        if self.is_group_active() {
            return Err(UndoError::GroupActive.to_string());
        }
        self.capacity = capacity;
        self.enforce_bounds();
        Ok(())
    }

    fn set_memory_budget_bytes(&mut self, budget_bytes: usize) -> Result<(), String> {
        if budget_bytes == 0 {
            return Err("DAW undo memory budget must be at least 1 byte".into());
        }
        if self.is_group_active() {
            return Err(UndoError::GroupActive.to_string());
        }
        self.memory_budget_bytes = budget_bytes;
        self.enforce_bounds();
        Ok(())
    }

    fn enforce_bounds(&mut self) {
        while self.undo_stack.len() > self.capacity {
            self.undo_stack.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        while self.memory_stats().total_bytes > self.memory_budget_bytes {
            if self.undo_stack.pop_front().is_some() {
                self.dropped = self.dropped.saturating_add(1);
                self.memory_evictions = self.memory_evictions.saturating_add(1);
            } else if !self.redo_stack.is_empty() {
                // Evict the furthest redo step first so nearer redo steps stay valid.
                self.redo_stack.remove(0);
                self.memory_evictions = self.memory_evictions.saturating_add(1);
            } else {
                break;
            }
        }
        self.prune_evicted_save_point();
    }

    fn prune_evicted_save_point(&mut self) {
        if let DawSavePoint::AtPos(saved) = self.save_point {
            let max_reachable = self.logical_pos() + self.redo_stack.len() as u64;
            if saved < self.dropped || saved > max_reachable {
                self.save_point = DawSavePoint::None;
            }
        }
    }
}

/// Interactive Audio Studio Live DAW v2 Workspace backed by `daw::Project` (`Format::V2`).
pub struct DawWorkspace {
    /// Shared with playback and bounce threads only while they render the song.
    project: Arc<Project>,
    /// Shared-buffer mirror of the live song used by bounded undo/redo.
    arrangement: DawArrangement,
    /// Bounded, memory-budgeted edit history with save-point tracking.
    history: DawUndoHistory,
    catalog: BTreeMap<String, DiscoveredClapPlugin>,
    duplicate_plugin_ids: Vec<(String, PathBuf)>,
    last_bounce: Option<Arc<Bounce>>,
    bounce_job: Option<BounceJob>,
    bounce_error: Option<String>,
    last_export: Option<BounceExportSummary>,
    recorder: Option<Recorder>,
    /// A finished recording that could not be placed in the song yet.
    unplaced_take: Option<CapturedTake>,
    transport: Option<Transport>,
    transport_block_frames: usize,
    last_live_report: Option<LivePlayReport>,
    playback: Option<SongPlayback>,
    selected_track: usize,
    master_gain: f64,
    master_mute: bool,
    bpm: f64,
    path: Option<PathBuf>,
}

impl DawWorkspace {
    /// Creates a blank v2 DAW workspace with the given duration in seconds (up to 600 s).
    pub fn new(duration_seconds: f64) -> Result<Self, String> {
        let dur = seconds_to_time(duration_seconds)?;
        Self::with_duration(dur)
    }

    /// Creates a blank v2 DAW workspace with an exact timeline duration.
    pub fn with_duration(duration: Time) -> Result<Self, String> {
        let project = Project::new_v2(duration)?;
        Ok(Self {
            project: Arc::new(project),
            arrangement: DawArrangement::new_v2(duration),
            history: DawUndoHistory::default(),
            catalog: BTreeMap::new(),
            duplicate_plugin_ids: Vec::new(),
            last_bounce: None,
            bounce_job: None,
            bounce_error: None,
            last_export: None,
            recorder: None,
            unplaced_take: None,
            transport: None,
            transport_block_frames: DEFAULT_BLOCK_FRAMES,
            last_live_report: None,
            playback: None,
            selected_track: 0,
            master_gain: 1.0,
            master_mute: false,
            bpm: 120.0,
            path: None,
        })
    }

    #[must_use]
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// A read-only song for offline jobs. The same copy-on-write boundary as
    /// bounce and playback keeps a later edit on the workspace thread.
    pub(crate) fn project_snapshot(&self) -> Arc<Project> {
        Arc::clone(&self.project)
    }

    #[must_use]
    pub fn format(&self) -> Format {
        self.project.format()
    }

    #[must_use]
    pub fn duration(&self) -> Time {
        self.project.duration()
    }

    #[must_use]
    pub fn master_gain(&self) -> f64 {
        self.master_gain
    }

    #[must_use]
    pub fn master_mute(&self) -> bool {
        self.master_mute
    }

    #[must_use]
    pub fn bpm(&self) -> f64 {
        self.bpm
    }

    pub fn set_bpm(&mut self, bpm: f64) -> Result<(), String> {
        if !bpm.is_finite() || !(20.0..=300.0).contains(&bpm) {
            return Err("BPM must be between 20 and 300".into());
        }
        self.bpm = bpm;
        Ok(())
    }

    #[must_use]
    pub fn dirty(&self) -> bool {
        self.history.is_dirty()
    }

    /// Marks the current song state as the clean save point while keeping undo/redo history.
    pub fn mark_saved(&mut self) {
        self.history.mark_saved();
    }

    /// Clears undo/redo history and sets the dirty state (`clean = true` marks the current state saved).
    pub fn clear_undo_history(&mut self, clean: bool) {
        self.history.clear(clean);
        self.compact_unreferenced_punches();
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.history.undo_len()
    }

    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.history.redo_len()
    }

    #[must_use]
    pub fn undo_capacity(&self) -> usize {
        self.history.capacity
    }

    #[must_use]
    pub fn undo_dropped(&self) -> u64 {
        self.history.dropped
    }

    #[must_use]
    pub fn is_undo_group_active(&self) -> bool {
        self.history.is_group_active()
    }

    #[must_use]
    pub fn undo_memory_budget_bytes(&self) -> usize {
        self.history.memory_budget_bytes
    }

    #[must_use]
    pub fn undo_memory_stats(&self) -> DawUndoMemoryStats {
        self.history.memory_stats()
    }

    /// Configures the maximum number of undo steps retained (must be `>= 1`).
    /// Refused while an undo group is open.
    pub fn set_undo_capacity(&mut self, capacity: usize) -> Result<(), String> {
        self.history.set_capacity(capacity)?;
        self.compact_unreferenced_punches();
        Ok(())
    }

    /// Configures the hard memory budget in bytes retained by undo/redo history (must be `>= 1`).
    /// Evicts oldest undo entries (and furthest redo entries if needed) so accounted memory
    /// stays strictly within `budget_bytes`. Refused while an undo group is open.
    pub fn set_undo_memory_budget_bytes(&mut self, budget_bytes: usize) -> Result<(), String> {
        self.history.set_memory_budget_bytes(budget_bytes)?;
        self.compact_unreferenced_punches();
        Ok(())
    }

    /// Opens an undo group so subsequent edits commit as one atomic undo/redo entry.
    pub fn begin_undo_group(&mut self, label: impl Into<String>) -> Result<(), String> {
        self.history.begin_group(label)
    }

    /// Commits the active undo group into a single bounded undo entry.
    pub fn commit_undo_group(&mut self) -> Result<(), String> {
        self.history.commit_group()?;
        self.compact_unreferenced_punches();
        Ok(())
    }

    /// Aborts the active undo group, reverting all edits applied since [`Self::begin_undo_group`].
    pub fn abort_undo_group(&mut self) -> Result<(), String> {
        let (grp, prev_save_point) = self.history.take_group_for_abort()?;
        if grp.steps.is_empty() {
            return Ok(());
        }
        match self.apply_steps_reverse(&grp.steps) {
            Ok(needs_rebuild) => {
                if needs_rebuild && let Err(e) = self.rebuild_project_from_arrangement() {
                    self.rollback_reversed_steps(&grp.steps, grp.steps.len(), true);
                    self.history.restore_aborted_group(grp, prev_save_point);
                    return Err(e);
                }
                self.compact_unreferenced_punches();
                self.drop_renders();
                Ok(())
            }
            Err(e) => {
                self.history.restore_aborted_group(grp, prev_save_point);
                Err(e)
            }
        }
    }

    /// Undoes one DAW edit step. Returns `Ok(true)` if an edit was undone, or `Ok(false)` when empty.
    pub fn undo(&mut self) -> Result<bool, String> {
        if self.history.is_group_active() {
            return Err(UndoError::GroupActive.to_string());
        }
        let Some(step) = self.history.undo_stack.pop_back() else {
            return Ok(false);
        };
        match self.apply_step_reverse(&step) {
            Ok(needs_rebuild) => {
                if needs_rebuild && let Err(e) = self.rebuild_project_from_arrangement() {
                    if let Ok(true) = self.apply_step_forward(&step) {
                        let _ = self.rebuild_project_from_arrangement();
                    }
                    self.history.undo_stack.push_back(step);
                    return Err(e);
                }
                self.history.redo_stack.push(step);
                self.drop_renders();
                Ok(true)
            }
            Err(e) => {
                self.history.undo_stack.push_back(step);
                Err(e)
            }
        }
    }

    /// Redoes one DAW edit step. Returns `Ok(true)` if an edit was redone, or `Ok(false)` when empty.
    pub fn redo(&mut self) -> Result<bool, String> {
        if self.history.is_group_active() {
            return Err(UndoError::GroupActive.to_string());
        }
        let Some(step) = self.history.redo_stack.pop() else {
            return Ok(false);
        };
        match self.apply_step_forward(&step) {
            Ok(needs_rebuild) => {
                if needs_rebuild && let Err(e) = self.rebuild_project_from_arrangement() {
                    if let Ok(true) = self.apply_step_reverse(&step) {
                        let _ = self.rebuild_project_from_arrangement();
                    }
                    self.history.redo_stack.push(step);
                    return Err(e);
                }
                self.history.undo_stack.push_back(step);
                self.history.enforce_bounds();
                self.compact_unreferenced_punches();
                self.drop_renders();
                Ok(true)
            }
            Err(e) => {
                self.history.redo_stack.push(step);
                Err(e)
            }
        }
    }

    /// Returns the timeline placement and trim of audio take `name`.
    #[must_use]
    pub fn take_placement(&self, name: &str) -> Option<TakePlacement> {
        self.arrangement
            .take_index(name)
            .map(|i| self.arrangement.takes[i].placement())
    }

    /// Returns the immutable shared base [`AudioSampleBuffer`] backing audio take `name`.
    #[must_use]
    pub fn take_buffer_handle(&self, name: &str) -> Option<&AudioSampleBuffer> {
        self.arrangement
            .take_index(name)
            .map(|i| &self.arrangement.takes[i].audio.base)
    }

    /// Number of active punch overlays still layered on audio take `name`.
    #[must_use]
    pub fn take_punch_overlay_count(&self, name: &str) -> Option<usize> {
        self.arrangement
            .take_index(name)
            .map(|i| self.arrangement.takes[i].audio.punches.len())
    }

    /// Total payload bytes of punch overlays currently layered on audio take `name`.
    #[must_use]
    pub fn take_punch_overlay_bytes(&self, name: &str) -> Option<usize> {
        self.arrangement
            .take_index(name)
            .map(|i| self.arrangement.takes[i].audio.punch_overlay_bytes())
    }

    fn record_edit_step(&mut self, step: DawEditStep) {
        self.history.record_step(step);
        self.compact_unreferenced_punches();
    }

    /// Flattens leading punch overlays that are no longer referenced by undo/redo
    /// history into each live take's base buffer so evicted punches cannot grow
    /// memory without bound outside the history budget.
    fn compact_unreferenced_punches(&mut self) {
        if !self
            .arrangement
            .takes
            .iter()
            .any(|t| !t.audio.punches.is_empty())
        {
            return;
        }
        let referenced = self.history.referenced_buffer_ids();
        for take in &mut self.arrangement.takes {
            let flatten_count = take
                .audio
                .punches
                .iter()
                .take_while(|(_, buf)| !referenced.contains_key(&buf.id()))
                .count();
            if flatten_count > 0 {
                take.audio.flatten_prefix(flatten_count);
            }
            debug_assert!(
                take.audio
                    .punches
                    .iter()
                    .all(|(_, buf)| referenced.contains_key(&buf.id())),
                "all remaining punch overlays must still be accounted for in history"
            );
        }
    }

    fn apply_steps_reverse(&mut self, steps: &[DawEditStep]) -> Result<bool, String> {
        let mut needs_rebuild = false;
        let mut applied = 0usize;
        for sub in steps.iter().rev() {
            if needs_rebuild {
                // Materialize before any subsequent in-place step so `self.project`
                // matches `self.arrangement`.
                if let Err(e) = self.rebuild_project_from_arrangement() {
                    self.rollback_reversed_steps(steps, applied, true);
                    return Err(e);
                }
                needs_rebuild = false;
            }
            match self.apply_step_reverse(sub) {
                Ok(rebuild) => {
                    needs_rebuild |= rebuild;
                    applied += 1;
                }
                Err(e) => {
                    self.rollback_reversed_steps(steps, applied, needs_rebuild);
                    return Err(e);
                }
            }
        }
        Ok(needs_rebuild)
    }

    fn rollback_reversed_steps(
        &mut self,
        steps: &[DawEditStep],
        applied: usize,
        mut needs_rebuild: bool,
    ) {
        if applied == 0 {
            return;
        }
        for sub in &steps[steps.len() - applied..] {
            if needs_rebuild {
                let _ = self.rebuild_project_from_arrangement();
                needs_rebuild = false;
            }
            if let Ok(rebuild) = self.apply_step_forward(sub) {
                needs_rebuild |= rebuild;
            }
        }
        if needs_rebuild {
            let _ = self.rebuild_project_from_arrangement();
        }
    }

    fn apply_steps_forward(&mut self, steps: &[DawEditStep]) -> Result<bool, String> {
        let mut needs_rebuild = false;
        let mut applied = 0usize;
        for sub in steps {
            if needs_rebuild {
                if let Err(e) = self.rebuild_project_from_arrangement() {
                    self.rollback_forwarded_steps(steps, applied, true);
                    return Err(e);
                }
                needs_rebuild = false;
            }
            match self.apply_step_forward(sub) {
                Ok(rebuild) => {
                    needs_rebuild |= rebuild;
                    applied += 1;
                }
                Err(e) => {
                    self.rollback_forwarded_steps(steps, applied, needs_rebuild);
                    return Err(e);
                }
            }
        }
        Ok(needs_rebuild)
    }

    fn rollback_forwarded_steps(
        &mut self,
        steps: &[DawEditStep],
        applied: usize,
        mut needs_rebuild: bool,
    ) {
        if applied == 0 {
            return;
        }
        for sub in steps[..applied].iter().rev() {
            if needs_rebuild {
                let _ = self.rebuild_project_from_arrangement();
                needs_rebuild = false;
            }
            if let Ok(rebuild) = self.apply_step_reverse(sub) {
                needs_rebuild |= rebuild;
            }
        }
        if needs_rebuild {
            let _ = self.rebuild_project_from_arrangement();
        }
    }

    fn rebuild_project_from_arrangement(&mut self) -> Result<(), String> {
        let bytes = daw_wire::encode(&self.arrangement)?;
        let project = Project::load(&bytes)?;
        self.project = Arc::new(project);
        self.master_gain = self.arrangement.master_gain;
        self.master_mute = self.arrangement.master_mute;
        Ok(())
    }

    /// Applies `step` in reverse (undo). Returns `Ok(true)` when `self.project`
    /// must be rebuilt from `self.arrangement`, or `Ok(false)` when updated in place.
    fn apply_step_reverse(&mut self, step: &DawEditStep) -> Result<bool, String> {
        match step {
            DawEditStep::AddTake {
                index,
                old_duration,
                ..
            } => {
                if *index >= self.arrangement.takes.len() {
                    return Err("DAW undo take index out of range".into());
                }
                self.arrangement.takes.remove(*index);
                self.arrangement.duration = *old_duration;
                Ok(true)
            }
            DawEditStep::RemoveTake {
                index,
                take,
                removed_inserts,
                removed_sends,
            } => {
                let idx = (*index).min(self.arrangement.takes.len());
                self.arrangement.takes.insert(idx, take.clone());
                for (ins_idx, ins) in removed_inserts {
                    let pos = (*ins_idx).min(self.arrangement.inserts.len());
                    self.arrangement.inserts.insert(pos, ins.clone());
                }
                for (send_idx, send) in removed_sends {
                    let pos = (*send_idx).min(self.arrangement.track_sends.len());
                    self.arrangement.track_sends.insert(pos, send.clone());
                }
                Ok(true)
            }
            DawEditStep::PlaceTake { name, before, .. } => {
                self.project_mut()?
                    .place(name, before.start, before.source_in, before.length)?;
                if let Some(i) = self.arrangement.take_index(name) {
                    let take = &mut self.arrangement.takes[i];
                    take.start = before.start;
                    take.source_in = before.source_in;
                    take.length = before.length;
                }
                Ok(false)
            }
            DawEditStep::PunchTake {
                name,
                at,
                offset_frames,
                before_slice,
                after_slice,
            } => {
                self.project_mut()?
                    .punch(name, *at, before_slice.frames())?;
                if let Some(i) = self.arrangement.take_index(name) {
                    let punches = &mut self.arrangement.takes[i].audio.punches;
                    if punches.last().is_some_and(|(off, buf)| {
                        *off == *offset_frames && buf.id() == after_slice.id()
                    }) {
                        punches.pop();
                    } else {
                        punches.push((*offset_frames, before_slice.clone()));
                    }
                }
                Ok(false)
            }
            DawEditStep::AddMidiTrack { index, .. } => {
                if *index >= self.arrangement.midi_tracks.len() {
                    return Err("DAW undo MIDI track index out of range".into());
                }
                self.arrangement.midi_tracks.remove(*index);
                Ok(true)
            }
            DawEditStep::SetMidiNotes { name, before, .. } => {
                self.project_mut()?.set_notes(name, before.clone())?;
                if let Some(i) = self.arrangement.midi_index(name) {
                    self.arrangement.midi_tracks[i].notes = before.clone();
                }
                Ok(false)
            }
            DawEditStep::RemoveMidiTrack {
                index,
                track,
                removed_inserts,
                removed_sends,
            } => {
                let idx = (*index).min(self.arrangement.midi_tracks.len());
                self.arrangement.midi_tracks.insert(idx, track.clone());
                for (ins_idx, ins) in removed_inserts {
                    let pos = (*ins_idx).min(self.arrangement.inserts.len());
                    self.arrangement.inserts.insert(pos, ins.clone());
                }
                for (send_idx, send) in removed_sends {
                    let pos = (*send_idx).min(self.arrangement.track_sends.len());
                    self.arrangement.track_sends.insert(pos, send.clone());
                }
                Ok(true)
            }
            DawEditStep::SetStrip { name, before, .. } => {
                self.project_mut()?.set_strip(name, before.clone())?;
                self.arrangement.set_strip(name, before.clone())?;
                Ok(false)
            }
            DawEditStep::SetMaster {
                before_gain,
                before_mute,
                ..
            } => {
                self.project_mut()?.set_master(*before_gain, *before_mute)?;
                self.arrangement.master_gain = *before_gain;
                self.arrangement.master_mute = *before_mute;
                self.master_gain = *before_gain;
                self.master_mute = *before_mute;
                Ok(false)
            }
            DawEditStep::SetDuration { before, .. } => {
                self.project_mut()?.set_duration(*before)?;
                self.arrangement.duration = *before;
                Ok(false)
            }
            DawEditStep::PushInsert { index, .. } => {
                if *index >= self.arrangement.inserts.len() {
                    return Err("DAW undo insert index out of range".into());
                }
                self.arrangement.inserts.remove(*index);
                Ok(true)
            }
            DawEditStep::DetachInserts { removed } => {
                self.arrangement.inserts = removed.clone();
                Ok(true)
            }
            DawEditStep::Group { steps, .. } => self.apply_steps_reverse(steps),
        }
    }

    /// Applies `step` forward (redo). Returns `Ok(true)` when `self.project`
    /// must be rebuilt from `self.arrangement`, or `Ok(false)` when updated in place.
    fn apply_step_forward(&mut self, step: &DawEditStep) -> Result<bool, String> {
        match step {
            DawEditStep::AddTake {
                index,
                take,
                new_duration,
                ..
            } => {
                self.arrangement.duration = *new_duration;
                let idx = (*index).min(self.arrangement.takes.len());
                self.arrangement.takes.insert(idx, take.clone());
                Ok(true)
            }
            DawEditStep::RemoveTake { index, take, .. } => {
                if *index >= self.arrangement.takes.len() {
                    return Err("DAW redo take index out of range".into());
                }
                self.arrangement.takes.remove(*index);
                self.arrangement
                    .inserts
                    .retain(|ins| ins.track != take.name);
                self.arrangement
                    .track_sends
                    .retain(|send| send.track != take.name);
                Ok(true)
            }
            DawEditStep::PlaceTake { name, after, .. } => {
                self.project_mut()?
                    .place(name, after.start, after.source_in, after.length)?;
                if let Some(i) = self.arrangement.take_index(name) {
                    let take = &mut self.arrangement.takes[i];
                    take.start = after.start;
                    take.source_in = after.source_in;
                    take.length = after.length;
                }
                Ok(false)
            }
            DawEditStep::PunchTake {
                name,
                at,
                offset_frames,
                after_slice,
                ..
            } => {
                self.project_mut()?.punch(name, *at, after_slice.frames())?;
                if let Some(i) = self.arrangement.take_index(name) {
                    self.arrangement.takes[i]
                        .audio
                        .punches
                        .push((*offset_frames, after_slice.clone()));
                }
                Ok(false)
            }
            DawEditStep::AddMidiTrack { index, track } => {
                let idx = (*index).min(self.arrangement.midi_tracks.len());
                self.arrangement.midi_tracks.insert(idx, track.clone());
                Ok(true)
            }
            DawEditStep::SetMidiNotes { name, after, .. } => {
                self.project_mut()?.set_notes(name, after.clone())?;
                if let Some(i) = self.arrangement.midi_index(name) {
                    self.arrangement.midi_tracks[i].notes = after.clone();
                }
                Ok(false)
            }
            DawEditStep::RemoveMidiTrack { index, track, .. } => {
                if *index >= self.arrangement.midi_tracks.len() {
                    return Err("DAW redo MIDI track index out of range".into());
                }
                self.arrangement.midi_tracks.remove(*index);
                self.arrangement
                    .inserts
                    .retain(|ins| ins.track != track.name);
                self.arrangement
                    .track_sends
                    .retain(|send| send.track != track.name);
                Ok(true)
            }
            DawEditStep::SetStrip { name, after, .. } => {
                self.project_mut()?.set_strip(name, after.clone())?;
                self.arrangement.set_strip(name, after.clone())?;
                Ok(false)
            }
            DawEditStep::SetMaster {
                after_gain,
                after_mute,
                ..
            } => {
                self.project_mut()?.set_master(*after_gain, *after_mute)?;
                self.arrangement.master_gain = *after_gain;
                self.arrangement.master_mute = *after_mute;
                self.master_gain = *after_gain;
                self.master_mute = *after_mute;
                Ok(false)
            }
            DawEditStep::SetDuration { after, .. } => {
                self.project_mut()?.set_duration(*after)?;
                self.arrangement.duration = *after;
                Ok(false)
            }
            DawEditStep::PushInsert { index, insert } => {
                let idx = (*index).min(self.arrangement.inserts.len());
                self.arrangement.inserts.insert(idx, insert.clone());
                Ok(true)
            }
            DawEditStep::DetachInserts { .. } => {
                self.arrangement.inserts.clear();
                self.project_mut()?.detach();
                Ok(false)
            }
            DawEditStep::Group { steps, .. } => self.apply_steps_forward(steps),
        }
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[must_use]
    pub fn catalog(&self) -> &BTreeMap<String, DiscoveredClapPlugin> {
        &self.catalog
    }

    /// Duplicate CLAP plugin IDs skipped during discovery instead of silently
    /// overwriting an already-cataloged plugin binary.
    #[must_use]
    pub fn duplicate_plugin_ids(&self) -> &[(String, PathBuf)] {
        &self.duplicate_plugin_ids
    }

    #[must_use]
    pub fn last_bounce(&self) -> Option<&Bounce> {
        self.last_bounce.as_deref()
    }

    #[must_use]
    pub fn last_live_report(&self) -> Option<&LivePlayReport> {
        self.last_live_report.as_ref()
    }

    #[must_use]
    pub fn track_names(&self) -> Vec<String> {
        self.project
            .strips()
            .map(|(name, _)| name.to_string())
            .collect()
    }

    #[must_use]
    pub fn midi_track_count(&self) -> usize {
        self.project.midi_tracks().count()
    }

    #[must_use]
    pub fn insert_list(&self) -> Vec<(String, String)> {
        self.project
            .inserts()
            .map(|(t, id)| (t.to_string(), id.to_string()))
            .collect()
    }

    /// Mutable project access. A render still running on another thread
    /// keeps its own snapshot, so an edit never waits for it.
    fn project_mut(&mut self) -> Result<&mut Project, String> {
        if Arc::get_mut(&mut self.project).is_none() {
            self.project = Arc::new(Project::load(&self.project.save()?)?);
        }
        Arc::get_mut(&mut self.project).ok_or_else(|| "DAW project is busy".into())
    }

    /// Drops everything rendered from the old song, including live playback of it.
    fn invalidate_render(&mut self) {
        self.drop_renders();
    }

    fn drop_renders(&mut self) {
        // Keep an export that already finished before its song goes stale.
        self.poll_bounce();
        self.playback = None;
        self.last_bounce = None;
        self.bounce_error = None;
        self.transport = None;
        // A running export still writes the song it was started for.
        self.bounce_job = self
            .bounce_job
            .take()
            .filter(|job| job.exporting)
            .map(|mut job| {
                job.stale = true;
                job
            });
    }

    pub fn set_duration(&mut self, duration: Time) -> Result<(), String> {
        let before = self.arrangement.duration;
        self.project_mut()?.set_duration(duration)?;
        if before == duration {
            return Ok(());
        }
        self.arrangement.duration = duration;
        self.record_edit_step(DawEditStep::SetDuration {
            before,
            after: duration,
        });
        self.invalidate_render();
        Ok(())
    }

    pub fn set_master(&mut self, gain: f64, mute: bool) -> Result<(), String> {
        let before_gain = self.arrangement.master_gain;
        let before_mute = self.arrangement.master_mute;
        self.project_mut()?.set_master(gain, mute)?;
        if before_gain.to_bits() == gain.to_bits() && before_mute == mute {
            return Ok(());
        }
        self.arrangement.master_gain = gain;
        self.arrangement.master_mute = mute;
        self.master_gain = gain;
        self.master_mute = mute;
        self.record_edit_step(DawEditStep::SetMaster {
            before_gain,
            before_mute,
            after_gain: gain,
            after_mute: mute,
        });
        self.invalidate_render();
        Ok(())
    }

    pub fn set_strip(&mut self, name: &str, strip: Strip) -> Result<(), String> {
        let before = self.strip(name)?.clone();
        self.project_mut()?.set_strip(name, strip.clone())?;
        if strip_eq_exact(&before, &strip) {
            return Ok(());
        }
        self.arrangement.set_strip(name, strip.clone())?;
        self.record_edit_step(DawEditStep::SetStrip {
            name: name.to_string(),
            before,
            after: strip,
        });
        self.invalidate_render();
        Ok(())
    }

    fn strip(&self, name: &str) -> Result<&Strip, String> {
        self.project
            .strips()
            .find(|(track, _)| *track == name)
            .map(|(_, strip)| strip)
            .ok_or_else(|| format!("no track named '{name}'"))
    }

    /// Constant linear gain of a track, or `None` while its gain is automated.
    pub fn strip_gain(&self, name: &str) -> Result<Option<f64>, String> {
        Ok(constant_gain(self.strip(name)?))
    }

    /// Sets a track's constant linear gain, from 0 to 4 (about +12 dB). Refused
    /// while the gain is automated, so automation is never lost.
    pub fn set_strip_gain(&mut self, name: &str, gain: f64) -> Result<(), String> {
        if !(0.0..=MAX_STRIP_GAIN).contains(&gain) {
            return Err(format!(
                "track gain must be between 0 and {MAX_STRIP_GAIN}, got {gain}"
            ));
        }
        let mut strip = self.strip(name)?.clone();
        if constant_gain(&strip).is_none() {
            return Err(format!("the gain of track '{name}' is automated"));
        }
        // An empty lane is unity gain, as on a new track.
        strip.gain = if gain == 1.0 {
            Vec::new()
        } else {
            vec![Point {
                tick: 0,
                value: gain,
            }]
        };
        self.set_strip(name, strip)
    }

    pub fn strip_mute(&self, name: &str) -> Result<bool, String> {
        Ok(self.strip(name)?.mute)
    }

    /// Mutes or unmutes a track in its stem and in the master.
    pub fn set_strip_mute(&mut self, name: &str, mute: bool) -> Result<(), String> {
        let mut strip = self.strip(name)?.clone();
        strip.mute = mute;
        self.set_strip(name, strip)
    }

    fn selected_track_name(&self) -> Result<String, String> {
        let names = self.track_names();
        names
            .get(self.selected_track % names.len().max(1))
            .cloned()
            .ok_or_else(|| "No tracks in v2 song yet".into())
    }

    /// Changes a constant track gain by `db` and returns the new linear gain.
    fn nudge_strip_gain(&mut self, name: &str, db: f64) -> Result<f64, String> {
        let gain = self
            .strip_gain(name)?
            .ok_or_else(|| format!("the gain of track '{name}' is automated"))?;
        let target = (20.0 * gain.log10()).max(MIN_GAIN_DB - GAIN_STEP_DB) + db;
        let gain = if target < MIN_GAIN_DB - 1e-9 {
            0.0
        } else if target.abs() < 1e-9 {
            1.0
        } else {
            10_f64.powf(target / 20.0).min(MAX_STRIP_GAIN)
        };
        self.set_strip_gain(name, gain)?;
        Ok(gain)
    }

    /// Records stereo 48 kHz PCM16 frames as an audio take on the v2 project.
    pub fn record_audio_take(
        &mut self,
        name: &str,
        start: Time,
        frames: &[[i16; 2]],
    ) -> Result<(), String> {
        self.project_mut()?.record(name, start, frames)?;
        let buffer = AudioSampleBuffer::from_slice(frames);
        self.record_added_take(
            name,
            start,
            buffer,
            self.arrangement.duration,
            self.arrangement.duration,
        )?;
        self.invalidate_render();
        Ok(())
    }

    /// Records a pre-allocated shared [`AudioSampleBuffer`] as an audio take without copying its buffer.
    pub fn record_audio_take_shared(
        &mut self,
        name: &str,
        start: Time,
        buffer: AudioSampleBuffer,
    ) -> Result<(), String> {
        self.project_mut()?.record(name, start, buffer.frames())?;
        self.record_added_take(
            name,
            start,
            buffer,
            self.arrangement.duration,
            self.arrangement.duration,
        )?;
        self.invalidate_render();
        Ok(())
    }

    /// Removes an existing audio take (and any inserts or aux sends targeting it).
    pub fn remove_take(&mut self, name: &str) -> Result<(), String> {
        let Some(index) = self.arrangement.take_index(name) else {
            return Err(format!("no audio take named '{name}'"));
        };
        let take = self.arrangement.takes.remove(index);
        let mut removed_inserts = Vec::new();
        let mut remaining_inserts = Vec::with_capacity(self.arrangement.inserts.len());
        for (i, ins) in self.arrangement.inserts.drain(..).enumerate() {
            if ins.track == name {
                removed_inserts.push((i, ins));
            } else {
                remaining_inserts.push(ins);
            }
        }
        self.arrangement.inserts = remaining_inserts;

        let mut removed_sends = Vec::new();
        let mut remaining_sends = Vec::with_capacity(self.arrangement.track_sends.len());
        for (i, send) in self.arrangement.track_sends.drain(..).enumerate() {
            if send.track == name {
                removed_sends.push((i, send));
            } else {
                remaining_sends.push(send);
            }
        }
        self.arrangement.track_sends = remaining_sends;

        if let Err(e) = self.rebuild_project_from_arrangement() {
            self.arrangement.takes.insert(index, take);
            for (i, ins) in removed_inserts {
                self.arrangement.inserts.insert(i, ins);
            }
            for (i, send) in removed_sends {
                self.arrangement.track_sends.insert(i, send);
            }
            return Err(e);
        }

        self.record_edit_step(DawEditStep::RemoveTake {
            index,
            take,
            removed_inserts,
            removed_sends,
        });
        self.invalidate_render();
        Ok(())
    }

    fn record_added_take(
        &mut self,
        name: &str,
        start: Time,
        buffer: AudioSampleBuffer,
        old_duration: Time,
        new_duration: Time,
    ) -> Result<(), String> {
        let length = samples_to_time(buffer.frame_count() as i64)?;
        let take = DawTakeRecord {
            name: name.to_string(),
            start,
            source_in: Time(0),
            length,
            strip: Strip::default(),
            audio: LayeredTakeAudio::new(buffer),
        };
        let index = self.arrangement.takes.len();
        self.arrangement.duration = new_duration;
        self.arrangement.takes.push(take.clone());
        self.record_edit_step(DawEditStep::AddTake {
            index,
            take,
            old_duration,
            new_duration,
        });
        Ok(())
    }

    /// Imports a 48 kHz mono or stereo WAV (8/16/24/32-bit PCM or 32-bit float)
    /// as an audio take. Mono plays on both channels, and samples are stored as
    /// PCM16, with float peaks past full scale clipped. The song is lengthened
    /// when the take runs past its end. A failed import changes nothing.
    pub fn import_wav_take(
        &mut self,
        name: &str,
        start: Time,
        wav: &[u8],
    ) -> Result<WavImportReport, String> {
        let decoded = decode_take_wav(wav)?;
        let frames = wav_take_frames(&decoded)?;
        self.place_import(name, start, &decoded, frames)
    }

    /// Imports a WAV like [`Self::import_wav_take`], at any sample rate up to
    /// 384 kHz. Other rates are converted to 48 kHz, keeping pitch and length.
    pub fn import_wav_take_resampled(
        &mut self,
        name: &str,
        start: Time,
        wav: &[u8],
    ) -> Result<ResampledImportReport, String> {
        let decoded = decode_take_wav(wav)?;
        let source_rate = decoded.sample_rate;
        let frames = if source_rate == DAW_SAMPLE_RATE {
            wav_take_frames(&decoded)?
        } else {
            let source = stereo_frames(&decoded, sample_to_f64)?;
            daw_io::resample_to_project_rate(&source, source_rate)
        };
        let take = self.place_import(name, start, &decoded, frames)?;
        Ok(ResampledImportReport { take, source_rate })
    }

    fn place_import(
        &mut self,
        name: &str,
        start: Time,
        source: &AudioBuffer,
        frames: Vec<[i16; 2]>,
    ) -> Result<WavImportReport, String> {
        let frame_count = frames.len();
        let extended_song = self.place_new_take_owned(name, start, frames)?;
        Ok(WavImportReport {
            track: name.to_string(),
            frames: frame_count,
            source_channels: source.channels,
            source_format: source.format,
            extended_song,
        })
    }

    /// Adds a take from an owned buffer, lengthening the song when it runs past the end.
    fn place_new_take_owned(
        &mut self,
        name: &str,
        start: Time,
        frames: Vec<[i16; 2]>,
    ) -> Result<bool, String> {
        let (extended_song, old_duration, new_duration) =
            self.place_new_take_in_project(name, start, &frames)?;
        let buffer = AudioSampleBuffer::from_frames(frames);
        self.record_added_take(name, start, buffer, old_duration, new_duration)?;
        self.invalidate_render();
        Ok(extended_song)
    }

    /// Adds a take, lengthening the song when it runs past the end. Returns
    /// whether it did. A failure changes nothing.
    fn place_new_take(
        &mut self,
        name: &str,
        start: Time,
        frames: &[[i16; 2]],
    ) -> Result<bool, String> {
        let (extended_song, old_duration, new_duration) =
            self.place_new_take_in_project(name, start, frames)?;
        let buffer = AudioSampleBuffer::from_slice(frames);
        self.record_added_take(name, start, buffer, old_duration, new_duration)?;
        self.invalidate_render();
        Ok(extended_song)
    }

    fn place_new_take_in_project(
        &mut self,
        name: &str,
        start: Time,
        frames: &[[i16; 2]],
    ) -> Result<(bool, Time, Time), String> {
        if self.project.strips().any(|(track, _)| track == name) {
            return Err(format!("a track named '{name}' already exists"));
        }
        let end = start
            .to_samples(i64::from(DAW_SAMPLE_RATE))
            .ok()
            .and_then(|at| at.checked_add(frames.len() as i64))
            .ok_or("invalid take start time")?;
        let end = samples_to_time(end)?;
        let old_duration = self.project.duration();
        let extended_song = end.0 > old_duration.0;
        let new_duration = if extended_song { end } else { old_duration };
        let pcm16 =
            mediaio::wav::encode_pcm16_stereo_wav_bytes(DAW_SAMPLE_RATE, frames.as_flattened());
        let project = self.project_mut()?;
        if extended_song {
            project
                .set_duration(end)
                .map_err(|e| format!("take does not fit in the song: {e}"))?;
        }
        if let Err(e) = project.import(name, start, &pcm16) {
            if extended_song {
                project.set_duration(old_duration)?;
            }
            return Err(e);
        }
        Ok((extended_song, old_duration, new_duration))
    }

    /// Imports the WAV file at `path`. See [`Self::import_wav_take`].
    pub fn import_wav_file(
        &mut self,
        name: &str,
        start: Time,
        path: &Path,
    ) -> Result<WavImportReport, String> {
        let bytes = read_wav_file(path)?;
        self.import_wav_take(name, start, &bytes)
            .map_err(|e| format!("cannot import WAV {}: {e}", path.display()))
    }

    /// Imports the WAV file at `path`. See [`Self::import_wav_take_resampled`].
    pub fn import_wav_file_resampled(
        &mut self,
        name: &str,
        start: Time,
        path: &Path,
    ) -> Result<ResampledImportReport, String> {
        let bytes = read_wav_file(path)?;
        self.import_wav_take_resampled(name, start, &bytes)
            .map_err(|e| format!("cannot import WAV {}: {e}", path.display()))
    }

    /// Starts recording the default input (Linux) for the timeline position
    /// `at` and returns at once. Playback stops first.
    ///
    /// A missing input device is reported by [`Self::recording_state`] and
    /// [`Self::finish_recording`]. An earlier recording that was not placed in
    /// the song is discarded.
    pub fn start_recording(&mut self, at: Time) -> Result<(), String> {
        if matches!(
            self.recording_state(),
            RecordState::Starting | RecordState::Recording { .. }
        ) {
            return Err("a recording is already running".into());
        }
        let start = at
            .to_samples(i64::from(DAW_SAMPLE_RATE))
            .ok()
            .filter(|&n| samples_to_time(n) == Ok(at))
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("invalid recording start time")?;
        // Stop at the longest take the song can still hold.
        let lanes = self.project.strips().count() + self.project.aux_buses().len() + 1;
        let max_frames = MAX_TAKE_FRAMES
            .min(MAX_SONG_TRACK_FRAMES / lanes)
            .saturating_sub(start);
        if max_frames == 0 {
            return Err("the song has no room for a recording at this position".into());
        }
        self.stop_song();
        self.discard_recording();
        self.recorder = Some(Recorder::spawn(at, max_frames)?);
        Ok(())
    }

    #[must_use]
    pub fn recording_state(&self) -> RecordState {
        match (&self.recorder, &self.unplaced_take) {
            (Some(recorder), _) => recorder.state(),
            (None, Some(take)) => RecordState::Stopped {
                frames: take.frames.len(),
            },
            (None, None) => RecordState::Idle,
        }
    }

    /// Stops recording and adds the audio as the new track `name`. If the song
    /// refuses the take, for example because the name is in use, the audio is
    /// kept and this can be called again.
    pub fn finish_recording(&mut self, name: &str) -> Result<RecordReport, String> {
        if let Some(recorder) = self.recorder.take() {
            self.unplaced_take = Some(recorder.finish()?);
        }
        let take = self.unplaced_take.take().ok_or("no recording is running")?;
        match self.place_new_take(name, take.start, &take.frames) {
            Ok(extended_song) => Ok(RecordReport {
                track: name.to_string(),
                frames: take.frames.len(),
                dropped_frames: take.dropped_frames,
                extended_song,
                device_error: take.device_error,
            }),
            Err(e) => {
                self.unplaced_take = Some(take);
                Err(format!("the recording is kept but not in the song: {e}"))
            }
        }
    }

    /// Stops recording and drops the audio.
    pub fn discard_recording(&mut self) {
        self.recorder = None;
        self.unplaced_take = None;
    }

    /// Places and trims an existing audio take on the timeline.
    pub fn place_take(
        &mut self,
        name: &str,
        start: Time,
        source_in: Time,
        length: Time,
    ) -> Result<(), String> {
        let before = self.take_placement(name);
        self.project_mut()?.place(name, start, source_in, length)?;
        if let Some(i) = self.arrangement.take_index(name) {
            let before = before.unwrap_or_else(|| self.arrangement.takes[i].placement());
            let after = TakePlacement {
                start,
                source_in,
                length,
                frames: before.frames,
            };
            if before == after {
                return Ok(());
            }
            let take = &mut self.arrangement.takes[i];
            take.start = start;
            take.source_in = source_in;
            take.length = length;
            self.record_edit_step(DawEditStep::PlaceTake {
                name: name.to_string(),
                before,
                after,
            });
        }
        self.invalidate_render();
        Ok(())
    }

    /// Punches stereo PCM16 frames into an existing audio take.
    pub fn punch_take(&mut self, name: &str, at: Time, frames: &[[i16; 2]]) -> Result<(), String> {
        self.project_mut()?.punch(name, at, frames)?;
        if let Some(i) = self.arrangement.take_index(name) {
            let take = &mut self.arrangement.takes[i];
            let at_sample = at
                .to_samples(i64::from(DAW_SAMPLE_RATE))
                .map_err(|_| "invalid punch time")? as usize;
            let start_sample = take
                .start
                .to_samples(i64::from(DAW_SAMPLE_RATE))
                .map_err(|_| "invalid take start")? as usize;
            let source_in_sample = take
                .source_in
                .to_samples(i64::from(DAW_SAMPLE_RATE))
                .map_err(|_| "invalid take source_in")? as usize;
            let offset_frames = source_in_sample + (at_sample - start_sample);
            let before_frames = take.audio.read_slice(offset_frames, frames.len());
            if before_frames.as_slice() == frames {
                return Ok(());
            }
            let before_slice = AudioSampleBuffer::from_frames(before_frames);
            let after_slice = AudioSampleBuffer::from_slice(frames);
            take.audio
                .punches
                .push((offset_frames, after_slice.clone()));
            self.record_edit_step(DawEditStep::PunchTake {
                name: name.to_string(),
                at,
                offset_frames,
                before_slice,
                after_slice,
            });
        }
        self.invalidate_render();
        Ok(())
    }

    /// Authors a MIDI track from a [`MidiClip`] at `bpm`, converting clip ticks to
    /// sample-exact 48 kHz timeline `Note`s.
    pub fn add_midi_clip(
        &mut self,
        track_name: &str,
        clip: &MidiClip,
        bpm: f64,
    ) -> Result<usize, String> {
        let notes = midi_clip_to_project_notes(clip, bpm)?;
        let count = notes.len();
        self.add_midi_notes(track_name, notes)?;
        Ok(count)
    }

    /// Replaces an existing MIDI track's notes from a [`MidiClip`].
    pub fn set_midi_clip(
        &mut self,
        track_name: &str,
        clip: &MidiClip,
        bpm: f64,
    ) -> Result<usize, String> {
        let notes = midi_clip_to_project_notes(clip, bpm)?;
        let count = notes.len();
        self.set_midi_notes(track_name, notes)?;
        Ok(count)
    }

    /// Adds a MIDI track with sample-exact [`daw::project::Note`] events.
    pub fn add_midi_notes(&mut self, track_name: &str, notes: Vec<Note>) -> Result<(), String> {
        self.project_mut()?.add_midi(track_name, notes.clone())?;
        let track = DawMidiRecord {
            name: track_name.to_string(),
            strip: Strip::default(),
            notes,
        };
        let index = self.arrangement.midi_tracks.len();
        self.arrangement.midi_tracks.push(track.clone());
        self.record_edit_step(DawEditStep::AddMidiTrack { index, track });
        self.invalidate_render();
        Ok(())
    }

    /// Replaces a MIDI track's sample-exact [`daw::project::Note`] events.
    pub fn set_midi_notes(&mut self, track_name: &str, notes: Vec<Note>) -> Result<(), String> {
        let before = self
            .arrangement
            .midi_index(track_name)
            .map(|i| self.arrangement.midi_tracks[i].notes.clone());
        self.project_mut()?.set_notes(track_name, notes.clone())?;
        if let Some(i) = self.arrangement.midi_index(track_name) {
            let before = before.unwrap_or_default();
            if notes_eq_exact(&before, &notes) {
                return Ok(());
            }
            self.arrangement.midi_tracks[i].notes = notes.clone();
            self.record_edit_step(DawEditStep::SetMidiNotes {
                name: track_name.to_string(),
                before,
                after: notes,
            });
        }
        self.invalidate_render();
        Ok(())
    }

    /// Removes an existing MIDI track (and any inserts or aux sends targeting it).
    pub fn remove_midi_track(&mut self, name: &str) -> Result<(), String> {
        let Some(index) = self.arrangement.midi_index(name) else {
            return Err(format!("no MIDI track named '{name}'"));
        };
        let track = self.arrangement.midi_tracks.remove(index);
        let mut removed_inserts = Vec::new();
        let mut remaining_inserts = Vec::with_capacity(self.arrangement.inserts.len());
        for (i, ins) in self.arrangement.inserts.drain(..).enumerate() {
            if ins.track == name {
                removed_inserts.push((i, ins));
            } else {
                remaining_inserts.push(ins);
            }
        }
        self.arrangement.inserts = remaining_inserts;

        let mut removed_sends = Vec::new();
        let mut remaining_sends = Vec::with_capacity(self.arrangement.track_sends.len());
        for (i, send) in self.arrangement.track_sends.drain(..).enumerate() {
            if send.track == name {
                removed_sends.push((i, send));
            } else {
                remaining_sends.push(send);
            }
        }
        self.arrangement.track_sends = remaining_sends;

        if let Err(e) = self.rebuild_project_from_arrangement() {
            self.arrangement.midi_tracks.insert(index, track);
            for (i, ins) in removed_inserts {
                self.arrangement.inserts.insert(i, ins);
            }
            for (i, send) in removed_sends {
                self.arrangement.track_sends.insert(i, send);
            }
            return Err(e);
        }

        self.record_edit_step(DawEditStep::RemoveMidiTrack {
            index,
            track,
            removed_inserts,
            removed_sends,
        });
        self.invalidate_render();
        Ok(())
    }

    /// Discovers `.clap` plugins from standard OS CLAP paths (`CLAP_PATH`, `~/.clap`, `/usr/lib/clap`).
    pub fn discover_standard_plugins(&mut self) -> Vec<DiscoveredClapPlugin> {
        let candidates = discover_clap_plugins();
        self.probe_and_register_candidates(&candidates)
    }

    /// Discovers `.clap` bundles (via `discover_clap_plugins_in`) and on Linux also probes
    /// non-symlink `.so` CLAP plugin shared objects inside explicit, **trusted** `search_dirs`.
    ///
    /// # Security
    /// Probing a shared object calls `dlopen`, which executes its native library constructors.
    /// Callers MUST only pass explicit, trusted plugin directories.
    ///
    /// When multiple binaries expose the same CLAP plugin ID, the first cataloged entry is kept
    /// and subsequent conflicting binaries are recorded in [`Self::duplicate_plugin_ids`] rather
    /// than silently overwriting the catalog entry.
    pub fn discover_plugins_in_dirs(
        &mut self,
        search_dirs: &[PathBuf],
    ) -> Vec<DiscoveredClapPlugin> {
        let candidates = discover_clap_plugins_in(search_dirs);
        #[cfg(target_os = "linux")]
        let candidates = {
            let mut candidates = candidates;
            let mut seen_canon: HashSet<PathBuf> = candidates
                .iter()
                .filter_map(|p| fs::canonicalize(p).ok())
                .collect();
            let mut visited_dirs = HashSet::new();
            for dir in search_dirs {
                collect_linux_so_plugins(
                    dir,
                    0,
                    &mut visited_dirs,
                    &mut seen_canon,
                    &mut candidates,
                );
            }
            candidates.sort();
            candidates
        };
        self.probe_and_register_candidates(&candidates)
    }

    /// Explicitly probes and registers a trusted `.clap` or `.so` plugin file in the catalog.
    ///
    /// Returns an error if a different binary path is already registered under the same CLAP
    /// plugin ID (preventing silent overwrite).
    pub fn register_plugin_path(&mut self, path: &Path) -> Result<DiscoveredClapPlugin, String> {
        let instance = ClapPluginInstance::load(path).map_err(|e| e.to_string())?;
        let id = instance.identity().id.clone();
        if let Some(existing) = self.catalog.get(&id) {
            let existing_canon =
                fs::canonicalize(&existing.path).unwrap_or_else(|_| existing.path.clone());
            let new_canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            if existing_canon == new_canon {
                return Ok(existing.clone());
            }
            return Err(format!(
                "duplicate CLAP plugin id '{id}' (already registered from {}, refusing {})",
                existing.path.display(),
                path.display()
            ));
        }
        let entry = DiscoveredClapPlugin {
            path: path.to_path_buf(),
            identity: instance.identity().clone(),
            params: instance.params().to_vec(),
        };
        self.catalog.insert(id, entry.clone());
        Ok(entry)
    }

    fn probe_and_register_candidates(
        &mut self,
        candidates: &[PathBuf],
    ) -> Vec<DiscoveredClapPlugin> {
        let mut discovered = Vec::new();
        for path in candidates {
            let Ok(instance) = ClapPluginInstance::load(path) else {
                continue;
            };
            let id = instance.identity().id.clone();
            if let Some(existing) = self.catalog.get(&id) {
                let existing_canon =
                    fs::canonicalize(&existing.path).unwrap_or_else(|_| existing.path.clone());
                let new_canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
                if existing_canon != new_canon {
                    let dup = (id, path.clone());
                    if !self.duplicate_plugin_ids.contains(&dup) {
                        self.duplicate_plugin_ids.push(dup);
                    }
                }
                continue;
            }
            let entry = DiscoveredClapPlugin {
                path: path.clone(),
                identity: instance.identity().clone(),
                params: instance.params().to_vec(),
            };
            self.catalog.insert(id, entry.clone());
            discovered.push(entry);
        }
        discovered
    }

    /// Appends a cataloged CLAP plugin to a take or MIDI track's insert chain (v2),
    /// optionally configuring initial parameter values and sample-exact automation events.
    pub fn push_insert(
        &mut self,
        track_name: &str,
        plugin_id: &str,
        param_overrides: &[(u32, f64)],
        events: Vec<Event>,
    ) -> Result<(), String> {
        let entry = self
            .catalog
            .get(plugin_id)
            .ok_or_else(|| format!("CLAP plugin '{plugin_id}' not found in workspace catalog"))?
            .clone();
        let mut instance = ClapPluginInstance::load(&entry.path).map_err(|e| e.to_string())?;
        for &(param_id, value) in param_overrides {
            instance
                .set_param_value(param_id, value)
                .map_err(|e| e.to_string())?;
        }
        instance.flush_params().map_err(|e| e.to_string())?;
        let state = Arc::<[u8]>::from(instance.save_state().map_err(|e| e.to_string())?);
        let id = instance.identity().id.clone();
        let version = instance.identity().version.clone();
        self.project_mut()?
            .push_insert(track_name, instance, events.clone())?;
        let insert = DawInsertRecord {
            track: track_name.to_string(),
            id,
            version,
            events,
            state,
        };
        let index = self.arrangement.inserts.len();
        self.arrangement.inserts.push(insert.clone());
        self.record_edit_step(DawEditStep::PushInsert { index, insert });
        self.invalidate_render();
        Ok(())
    }

    /// Detaches all CLAP inserts from the project.
    pub fn detach_inserts(&mut self) {
        self.playback = None;
        // Snapshotting a valid in-memory project only fails past the save size
        // limit. The inserts then stay attached rather than being half removed.
        if let Ok(project) = self.project_mut() {
            project.detach();
            if !self.arrangement.inserts.is_empty() {
                let removed = std::mem::take(&mut self.arrangement.inserts);
                self.record_edit_step(DawEditStep::DetachInserts { removed });
            }
            self.invalidate_render();
        }
    }

    /// Instantiates fresh CLAP instances in `Project::inserts()` order and bounces
    /// all stems + master WAV.
    ///
    /// Blocks until the render is done. See [`Self::start_bounce`].
    pub fn bounce(&mut self) -> Result<&Bounce, String> {
        let bounce = render_song(&self.project, &self.insert_paths()?)?;
        let transport = Transport::from_bounce(&bounce, self.transport_block_frames)?;
        self.transport = Some(transport);
        self.bounce_error = None;
        // This render replaces a background one of the same song.
        self.bounce_job = self.bounce_job.take().filter(|job| job.exporting);
        Ok(self.last_bounce.insert(Arc::new(bounce)))
    }

    /// Starts bouncing the song on `pool` and returns the job id at once.
    ///
    /// [`Self::bounce_state`] reports progress. [`Self::poll_bounce`] makes the
    /// result available through [`Self::last_bounce`]. Editing the song
    /// abandons the bounce.
    pub fn start_bounce(&mut self, pool: &mut BackgroundComputePool) -> Result<u64, String> {
        self.require_no_bounce_job()?;
        let source = BounceSource::Render(Arc::clone(&self.project), self.insert_paths()?);
        self.spawn_bounce(pool, source, None)
    }

    /// Starts writing the files of [`Self::export_bounce_wavs`] on `pool`,
    /// rendering first if needed, and returns the job id at once.
    ///
    /// The files hold the song as it is now, even if it is edited meanwhile.
    /// [`Self::last_export`] lists them once [`Self::poll_bounce`] has seen the
    /// job finish.
    pub fn start_export(
        &mut self,
        pool: &mut BackgroundComputePool,
        dir: &Path,
        include_daw_file: bool,
    ) -> Result<u64, String> {
        self.start_export_with_sources(pool, dir, include_daw_file, None)
    }

    fn start_export_with_sources(
        &mut self,
        pool: &mut BackgroundComputePool,
        dir: &Path,
        include_daw_file: bool,
        sources: Option<daw_io::SharedSources>,
    ) -> Result<u64, String> {
        self.require_no_bounce_job()?;
        let source = match &self.last_bounce {
            Some(bounce) => BounceSource::Bounced(Arc::clone(bounce)),
            None => BounceSource::Render(Arc::clone(&self.project), self.insert_paths()?),
        };
        let target = ExportTarget {
            dir: dir.to_path_buf(),
            song: include_daw_file.then(|| self.project.save()).transpose()?,
            sources,
        };
        self.last_export = None;
        self.spawn_bounce(pool, source, Some(target))
    }

    fn require_no_bounce_job(&mut self) -> Result<(), String> {
        self.poll_bounce();
        if self.bounce_job.is_some() {
            return Err("a bounce or export is already running".into());
        }
        if self.project.strips().next().is_none() {
            return Err("nothing to bounce: add an audio take or MIDI clip first".into());
        }
        Ok(())
    }

    fn spawn_bounce(
        &mut self,
        pool: &mut BackgroundComputePool,
        source: BounceSource,
        export: Option<ExportTarget>,
    ) -> Result<u64, String> {
        let (job, id) = BounceJob::spawn(pool, source, export)?;
        self.bounce_job = Some(job);
        self.bounce_error = None;
        Ok(id)
    }

    /// State of the background bounce or export, or of the last bounce.
    #[must_use]
    pub fn bounce_state(&self) -> BounceState {
        if let Some(job) = &self.bounce_job {
            return job.state();
        }
        match (&self.bounce_error, &self.last_bounce) {
            (Some(error), _) => BounceState::Failed(error.clone()),
            (None, Some(_)) => BounceState::Finished,
            (None, None) => BounceState::Idle,
        }
    }

    /// Collects a finished background bounce or export. Never waits.
    pub fn poll_bounce(&mut self) -> BounceState {
        if let Some(job) = &self.bounce_job
            && let Some(result) = job.take()
        {
            let stale = job.stale;
            self.bounce_job = None;
            match result {
                Ok(output) => {
                    if !stale {
                        self.last_bounce = Some(output.bounce);
                    }
                    if output.export.is_some() {
                        self.last_export = output.export;
                    }
                }
                Err(error) => self.bounce_error = Some(error),
            }
        }
        self.bounce_state()
    }

    /// Files written by the last finished background export.
    #[must_use]
    pub fn last_export(&self) -> Option<&BounceExportSummary> {
        self.last_export.as_ref()
    }

    /// Plugin binaries for every insert, in `Project::inserts()` order.
    fn insert_paths(&self) -> Result<Vec<PathBuf>, String> {
        self.project
            .inserts()
            .map(|(_track, plugin_id)| {
                self.catalog
                    .get(plugin_id)
                    .map(|entry| entry.path.clone())
                    .ok_or_else(|| {
                        format!(
                            "missing discovered CLAP plugin '{plugin_id}' required to bounce this project"
                        )
                    })
            })
            .collect()
    }

    /// Publishes the latest bounced master WAV (bouncing first if needed) into `AssetDb`.
    pub fn publish_master_to_asset_db(&mut self, db: &mut AssetDb) -> Result<String, String> {
        self.poll_bounce();
        let master = match &self.last_bounce {
            Some(bounce) => bounce.master.clone(),
            None => self.bounce()?.master.clone(),
        };
        let uri = "audio://daw/v2_master.wav".to_string();
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "wav_pcm16_stereo".into());
        meta.insert("sample_rate".into(), DAW_SAMPLE_RATE.to_string());
        meta.insert("bytes".into(), master.len().to_string());
        meta.insert("tracks".into(), self.project.strips().count().to_string());
        db.upsert(&uri, AssetKind::Audio, master, meta);
        Ok(uri)
    }

    /// Writes `master.wav`, `stem-<track>.wav` for every stem, and optionally `song.daw`
    /// into `dir` using symlink-safe atomic file creation.
    pub fn export_bounce_wavs(
        &mut self,
        dir: &Path,
        include_daw_file: bool,
    ) -> Result<BounceExportSummary, String> {
        ensure_safe_dir(dir, "DAW bounce output")?;
        self.poll_bounce();
        if self.last_bounce.is_none() {
            let _ = self.bounce()?;
        }
        let bounce = self.last_bounce.as_ref().ok_or("missing bounced audio")?;
        let song = include_daw_file.then(|| self.project.save()).transpose()?;
        write_bounce_wavs(bounce, song.as_deref(), dir, None)
    }

    /// Enumerates host audio devices via `audio_device::backend::enumerate_devices`.
    pub fn enumerate_audio_devices() -> Result<Inventory, String> {
        enumerate_devices()
    }

    fn ensure_transport(&mut self, block_frames: usize) -> Result<&mut Transport, String> {
        if block_frames == 0 {
            return Err("block_frames must be > 0".into());
        }
        self.poll_playback();
        self.poll_bounce();
        if self.last_bounce.is_none() {
            let _ = self.bounce()?;
        }
        if self.transport.is_none() || self.transport_block_frames != block_frames {
            let prev_pos = self.transport.as_ref().map(Transport::position);
            let bounce = self.last_bounce.as_ref().ok_or("missing bounced master")?;
            let mut transport = Transport::from_bounce(bounce, block_frames)?;
            if let Some(pos) = prev_pos {
                let _ = transport.seek(pos);
            }
            self.transport = Some(transport);
            self.transport_block_frames = block_frames;
        }
        Ok(self.transport.as_mut().expect("transport initialized"))
    }

    /// Moves the transport playhead to `at`. A playing song continues from there.
    pub fn seek(&mut self, at: Time) -> Result<(), String> {
        let block = self.transport_block_frames;
        self.ensure_transport(block)?.seek(at)?;
        if self.is_song_playing() {
            self.play_song()?;
        }
        Ok(())
    }

    /// Starts playing the song from the playhead to its end and returns at once.
    ///
    /// A playback thread renders the song if needed, opens the default output
    /// (SDL on Linux, [`crate::studio_audio::StudioAudioOut`] elsewhere) and
    /// streams to it. Later failures, such as a missing audio device, are
    /// reported by [`Self::song_state`]. Playing again restarts the song, and
    /// any edit to the song stops it.
    pub fn play_song(&mut self) -> Result<(), String> {
        self.stop_song();
        self.poll_bounce();
        if self.project.strips().next().is_none() {
            return Err("nothing to play: add an audio take or MIDI clip first".into());
        }
        let source = match &self.last_bounce {
            Some(bounce) => SongSource::Bounced(Arc::clone(bounce)),
            None => SongSource::Render(Arc::clone(&self.project), self.insert_paths()?),
        };
        let start = self.transport.as_ref().map_or(Time(0), Transport::position);
        let start = if start.0 >= self.project.duration().0 {
            Time(0)
        } else {
            start
        };
        let start_frame = start
            .to_samples(i64::from(DAW_SAMPLE_RATE))
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("invalid playhead position")?;
        self.playback = Some(SongPlayback::spawn(source, start_frame)?);
        Ok(())
    }

    /// Stops song playback and releases the audio device. Returns whether the
    /// song was playing. The playhead returns to where playback started.
    pub fn stop_song(&mut self) -> bool {
        let stopped = self.playback.as_mut().is_some_and(SongPlayback::stop);
        self.poll_playback();
        stopped
    }

    /// State of the current or most recent song playback.
    #[must_use]
    pub fn song_state(&self) -> SongState {
        self.playback
            .as_ref()
            .map_or(SongState::Idle, SongPlayback::state)
    }

    /// True while the song is starting or playing.
    #[must_use]
    pub fn is_song_playing(&self) -> bool {
        self.song_state().is_active()
    }

    /// Collects the render and the report produced by the playback thread.
    fn poll_playback(&mut self) {
        let Some(playback) = &self.playback else {
            return;
        };
        let mut progress = playback.shared.progress();
        if let Some(bounce) = progress.bounce.take() {
            self.last_bounce = Some(bounce);
        }
        if let Some(report) = progress.report.take() {
            self.last_live_report = Some(report);
        }
    }

    /// Current playhead position: live while the song plays, otherwise the
    /// transport position (zero before first bounce/seek).
    #[must_use]
    pub fn playhead_position(&self) -> Time {
        if let Some(playback) = &self.playback
            && playback.state() == SongState::Playing
            && let Ok(at) = samples_to_time(playback.shared.progress().frame as i64)
        {
            return at;
        }
        self.transport.as_ref().map_or(Time(0), Transport::position)
    }

    /// Streams `frames` from the playhead through the offline `NullSink` (all platforms).
    pub fn play_offline(
        &mut self,
        frames: usize,
        block_frames: usize,
    ) -> Result<LivePlayReport, String> {
        let transport = self.ensure_transport(block_frames)?;
        let mut sink = NullSink::new(DAW_SAMPLE_RATE, block_frames).map_err(|e| e.to_string())?;
        let report = transport.play(&mut sink, frames)?;
        let summary = LivePlayReport {
            blocks: report.blocks,
            frames: report.frames,
            xruns: report.xruns,
            driver: "null".to_string(),
            ring_underflows: 0,
            clean_continuity: report.xruns == 0,
        };
        self.last_live_report = Some(summary.clone());
        Ok(summary)
    }

    /// Streams `frames` from the playhead through Linux `audio_dsp::sink::DeviceSink`
    /// (`SDL_AUDIO_DRIVER` / `SDL_AUDIODRIVER`, e.g. `dummy`, `disk`, `pipewire`).
    #[cfg(target_os = "linux")]
    pub fn play_live_device(
        &mut self,
        frames: usize,
        block_frames: usize,
    ) -> Result<LivePlayReport, String> {
        use audio_dsp::sink::DeviceSink;
        self.stop_song();
        let transport = self.ensure_transport(block_frames)?;
        let mut sink = DeviceSink::open_default(DAW_SAMPLE_RATE, 2, block_frames)
            .map_err(|e| e.to_string())?;
        let report = transport.play(&mut sink, frames)?;
        let ev = sink.finish().map_err(|e| e.to_string())?;
        let summary = LivePlayReport {
            blocks: report.blocks,
            frames: report.frames,
            xruns: report.xruns.max(ev.ring_underflows),
            driver: ev.driver.clone(),
            ring_underflows: ev.ring_underflows,
            clean_continuity: ev.transport_continuity().is_clean(),
        };
        self.last_live_report = Some(summary.clone());
        Ok(summary)
    }

    /// Live `DeviceSink` transport stub for non-Linux targets (keeps Windows cross-builds clean).
    #[cfg(not(target_os = "linux"))]
    pub fn play_live_device(
        &mut self,
        _frames: usize,
        _block_frames: usize,
    ) -> Result<LivePlayReport, String> {
        Err("live DeviceSink transport is supported on Linux only".into())
    }

    /// Plays the current bounced mix over `DeviceSink` while capturing stereo 48 kHz input
    /// through `audio_device::backend::Capture`, then commits the captured take to the v2 project.
    #[cfg(target_os = "linux")]
    pub fn record_capture_overdub(
        &mut self,
        take_name: &str,
        at: Time,
        frames: usize,
        block_frames: usize,
        timeout: Duration,
    ) -> Result<LivePlayReport, String> {
        use audio_dsp::sink::DeviceSink;

        self.project().validate_record(take_name, at, frames)?;
        if block_frames == 0 {
            return Err("block_frames must be > 0".into());
        }
        self.stop_song();
        // Opened first, so a missing input is reported before anything plays.
        let mut capture = daw_io::open_input()?;
        // Validate the device ring before allocating the transport block.
        let mut sink = DeviceSink::open_default(DAW_SAMPLE_RATE, 2, block_frames)
            .map_err(|e| e.to_string())?;
        let transport = self.ensure_transport(block_frames)?;
        transport.seek(at)?;
        let (report, pcm) = transport.record(&mut sink, &mut capture, frames, timeout)?;
        let cap_ev = capture.finish()?;
        let play_ev = sink.finish().map_err(|e| e.to_string())?;
        self.project_mut()?.record(take_name, at, &pcm)?;
        let buffer = AudioSampleBuffer::from_frames(pcm);
        self.record_added_take(
            take_name,
            at,
            buffer,
            self.arrangement.duration,
            self.arrangement.duration,
        )?;
        self.invalidate_render();
        let summary = LivePlayReport {
            blocks: report.blocks,
            frames: report.frames,
            xruns: report.xruns.max(play_ev.ring_underflows),
            driver: play_ev.driver.clone(),
            ring_underflows: play_ev.ring_underflows,
            clean_continuity: play_ev.transport_continuity().is_clean()
                && cap_ev.transport_continuity().is_clean(),
        };
        self.last_live_report = Some(summary.clone());
        Ok(summary)
    }

    /// Capture overdub stub for non-Linux targets (keeps Windows cross-builds clean).
    #[cfg(not(target_os = "linux"))]
    pub fn record_capture_overdub(
        &mut self,
        _take_name: &str,
        _at: Time,
        _frames: usize,
        _block_frames: usize,
        _timeout: Duration,
    ) -> Result<LivePlayReport, String> {
        Err("live audio-device capture recording is supported on Linux only".into())
    }

    /// Serializes the v2 project to canonical `BSDAW2LE` bytes.
    pub fn save_daw_bytes(&self) -> Result<Vec<u8>, String> {
        self.project.save()
    }

    /// Loads a `.daw` (`BSDAW1LE` or `BSDAW2LE`) byte buffer while preserving the plugin catalog.
    pub fn load_daw_bytes(&mut self, bytes: &[u8]) -> Result<Format, String> {
        let project = Project::load(bytes)?;
        let arrangement = daw_wire::decode(bytes)?;
        let fmt = project.format();
        self.drop_renders();
        self.discard_recording();
        self.master_gain = arrangement.master_gain;
        self.master_mute = arrangement.master_mute;
        self.project = Arc::new(project);
        self.arrangement = arrangement;
        self.history.clear(true);
        self.selected_track = 0;
        Ok(fmt)
    }

    /// Saves the v2 project to `path` using a symlink-safe atomic rename.
    pub fn save_daw_file(&mut self, path: &Path) -> Result<usize, String> {
        let bytes = self.project.save()?;
        if let Some(parent) = path.parent() {
            ensure_safe_dir(parent, "DAW project parent")?;
        }
        write_bytes_atomic_safe(path, &bytes, "DAW v2 project")?;
        self.path = Some(path.to_path_buf());
        self.history.mark_saved();
        Ok(bytes.len())
    }

    /// Loads a `.daw` file from `path` (refusing symlinks and files exceeding 160 MiB).
    pub fn load_daw_file(&mut self, path: &Path) -> Result<Format, String> {
        let meta =
            fs::symlink_metadata(path).map_err(|e| format!("inspect {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("refusing non-regular DAW file {}", path.display()));
        }
        if meta.len() > MAX_DAW_V2_BYTES {
            return Err(format!(
                "DAW project {} exceeds 160 MiB limit",
                path.display()
            ));
        }
        let file = fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let opened_meta = file
            .metadata()
            .map_err(|e| format!("stat {}: {e}", path.display()))?;
        if !opened_meta.is_file() {
            return Err(format!("refusing non-regular DAW file {}", path.display()));
        }
        let mut bytes = Vec::new();
        file.take(MAX_DAW_V2_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if bytes.len() as u64 > MAX_DAW_V2_BYTES {
            return Err("DAW project exceeds 160 MiB limit".into());
        }
        let fmt = self.load_daw_bytes(&bytes)?;
        self.path = Some(path.to_path_buf());
        Ok(fmt)
    }

    pub(super) fn ui_summary(&self) -> DawUiSummary {
        DawUiSummary {
            active: true,
            track_count: self.project.strips().count(),
            midi_track_count: self.project.midi_tracks().count(),
            insert_count: self.project.inserts().count(),
            discovered_plugins: self.catalog.len(),
            last_blocks: self.last_live_report.as_ref().map_or(0, |r| r.blocks),
            last_xruns: self.last_live_report.as_ref().map_or(0, |r| r.xruns),
            last_master_bytes: self.last_bounce.as_ref().map_or(0, |b| b.master.len()),
            last_driver: self
                .last_live_report
                .as_ref()
                .map_or_else(String::new, |r| r.driver.clone()),
        }
    }

    pub(super) fn present(&self, fb: &mut StudioFramebuffer, status: &str) {
        let ink = rgb(235, 240, 247);
        let muted = rgb(161, 182, 205);
        let mint = rgb(106, 226, 183);
        let gold = rgb(249, 190, 97);
        let cyan = rgb(110, 212, 245);
        let panel = rgb(27, 36, 52);

        fb.fill_rect(0, 52, 1280, 668, rgb(16, 22, 33));
        fb.fill_rounded_rect(16, 70, 308, 590, 10, panel);
        fb.draw_text(32, 92, 2, "DAW V2 LIVE", ink);
        let dur_s = self.project.duration().0 as f64 / timeline::time::TICKS_PER_SECOND as f64;
        fb.draw_text(
            32,
            128,
            1,
            &format!(
                "BSDAW2LE  /  48 kHz  /  {dur_s:.1} s  /  {:.0} BPM",
                self.bpm
            ),
            mint,
        );
        fb.draw_text(
            32,
            150,
            1,
            &format!(
                "Tracks {}  (MIDI {})  Inserts {}",
                self.project.strips().count(),
                self.project.midi_tracks().count(),
                self.project.inserts().count()
            ),
            muted,
        );
        fb.draw_text(
            32,
            172,
            1,
            &format!(
                "CLAP Catalog {}   Master {:.0}% {}",
                self.catalog.len(),
                self.master_gain * 100.0,
                if self.master_mute { "MUTED" } else { "LIVE" }
            ),
            if self.master_mute { gold } else { cyan },
        );

        draw_button(fb, BTN_ADD_TAKE, "+ AUDIO TAKE", mint, true);
        draw_button(fb, BTN_ADD_MIDI, "+ MIDI CLIP", cyan, true);
        draw_button(fb, BTN_SCAN_CLAP, "SCAN CLAP", gold, false);
        draw_button(fb, BTN_NEXT_TRK, "NEXT TRACK", mint, false);
        draw_button(fb, BTN_BOUNCE, "BOUNCE WAV", mint, true);
        let song = self.song_state();
        let play_label = if song.is_active() {
            "STOP"
        } else {
            "PLAY LIVE"
        };
        draw_button(fb, BTN_PLAY_LIVE, play_label, cyan, true);
        draw_button(fb, BTN_PLAY_NULL, "PLAY OFFLINE", muted, false);
        draw_button(
            fb,
            BTN_MASTER_MUTE,
            if self.master_mute {
                "UNMUTE MST"
            } else {
                "MUTE MST"
            },
            gold,
            self.master_mute,
        );
        draw_button(fb, BTN_CLOSE, "BACK TO PATTERN", ink, false);

        let recording = self.recording_state();
        let capturing = matches!(
            recording,
            RecordState::Starting | RecordState::Recording { .. }
        );
        let record_label = match recording {
            RecordState::Idle | RecordState::Failed(_) => "RECORD",
            RecordState::Starting | RecordState::Recording { .. } => "STOP REC",
            RecordState::Stopped { .. } => "KEEP TAKE",
        };
        draw_button(fb, BTN_RECORD, record_label, gold, capturing);
        draw_button(fb, BTN_EXPORT, "EXPORT WAVS", mint, true);
        let track_muted = self
            .selected_track_name()
            .and_then(|name| self.strip_mute(&name))
            .unwrap_or(false);
        draw_button(
            fb,
            BTN_TRACK_MUTE,
            if track_muted {
                "UNMUTE TRK"
            } else {
                "MUTE TRK"
            },
            gold,
            track_muted,
        );
        draw_button(fb, BTN_GAIN_DOWN, "-3 DB", cyan, false);
        draw_button(fb, BTN_GAIN_UP, "+3 DB", cyan, false);
        let seconds = |frames: usize| frames as f64 / f64::from(DAW_SAMPLE_RATE);
        let (record_text, record_ink) = match &recording {
            RecordState::Idle => ("Record: idle".to_string(), muted),
            RecordState::Starting => ("Record: opening input".into(), cyan),
            RecordState::Recording { frames } => {
                (format!("Record: {:.1} s", seconds(*frames)), gold)
            }
            RecordState::Stopped { frames } => (
                format!("Record: {:.1} s not in song yet", seconds(*frames)),
                gold,
            ),
            RecordState::Failed(_) => ("Record: failed".into(), gold),
        };
        fb.draw_text(32, 566, 1, &record_text, record_ink);
        if let RecordState::Failed(error) = &recording {
            fb.draw_text(
                354,
                590,
                1,
                &format!("Recording failed: {error}")
                    .chars()
                    .take(136)
                    .collect::<String>(),
                gold,
            );
        }
        if let Some(export) = &self.last_export {
            fb.draw_text(
                32,
                588,
                1,
                &format!("Exported {} WAV files", export.stem_paths.len() + 1),
                mint,
            );
        }

        // The playback thread's newest report waits in `shared` until the next poll.
        let newest = self
            .playback
            .as_ref()
            .and_then(|p| p.shared.progress().report.clone());
        if song == SongState::Starting {
            fb.draw_text(32, 422, 1, "Transport: starting song", cyan);
        } else if song == SongState::Playing {
            let at_s = self.playhead_position().0 as f64 / timeline::time::TICKS_PER_SECOND as f64;
            fb.draw_text(
                32,
                422,
                1,
                &format!("Transport: playing {at_s:.1} / {dur_s:.1} s"),
                cyan,
            );
        } else if let SongState::Failed(error) = &song {
            fb.draw_text(32, 422, 1, "Transport: playback failed", gold);
            fb.draw_text(
                354,
                634,
                1,
                &format!("Playback failed: {error}")
                    .chars()
                    .take(136)
                    .collect::<String>(),
                gold,
            );
        } else if let Some(rep) = newest.as_ref().or(self.last_live_report.as_ref()) {
            fb.draw_text(
                32,
                422,
                1,
                &format!(
                    "Transport: drv={} blks={} xruns={}",
                    rep.driver, rep.blocks, rep.xruns
                ),
                if rep.xruns == 0 { mint } else { gold },
            );
        } else {
            fb.draw_text(32, 422, 1, "Transport: idle (bounce to stream)", muted);
        }
        let bounce = self.bounce_state();
        if bounce == BounceState::Running {
            fb.draw_text(32, 444, 1, "Bounce: working in background", cyan);
        } else if let BounceState::Failed(error) = &bounce {
            fb.draw_text(32, 444, 1, "Bounce: failed", gold);
            fb.draw_text(
                354,
                656,
                1,
                &format!("Bounce failed: {error}")
                    .chars()
                    .take(136)
                    .collect::<String>(),
                gold,
            );
        } else if let Some(ref b) = self.last_bounce {
            fb.draw_text(
                32,
                444,
                1,
                &format!(
                    "Bounce: master {} B, {} stems",
                    b.master.len(),
                    b.stems.len()
                ),
                mint,
            );
        } else if bounce == BounceState::Finished {
            fb.draw_text(32, 444, 1, "Bounce: ready", mint);
        }
        fb.draw_text(
            32,
            468,
            1,
            if self.dirty() {
                "Unsaved v2 edits"
            } else {
                "v2 synced"
            },
            if self.dirty() { gold } else { mint },
        );

        // Right-hand track / MIDI / insert chain lane overview
        fb.draw_text(354, 82, 2, "TRACKS, MIDI & CLAP INSERT CHAINS", ink);
        let strips: Vec<(String, Strip)> = self
            .project
            .strips()
            .map(|(n, s)| (n.to_string(), s.clone()))
            .collect();
        let midi_names: HashSet<String> = self
            .project
            .midi_tracks()
            .map(|(n, _)| n.to_string())
            .collect();
        if strips.is_empty() {
            fb.fill_rounded_rect(350, 120, 912, 74, 8, panel);
            fb.draw_text(
                372,
                148,
                1,
                "Empty v2 song. Click + AUDIO TAKE or + MIDI CLIP, scan CLAP plugins, then BOUNCE / PLAY LIVE.",
                muted,
            );
        } else {
            for (i, (name, strip)) in strips.iter().take(6).enumerate() {
                let y = 120 + i as i32 * 76;
                let bg = if i == self.selected_track % strips.len() {
                    rgb(36, 53, 70)
                } else {
                    panel
                };
                fb.fill_rounded_rect(350, y, 912, 66, 8, bg);
                let kind_tag = if midi_names.contains(name) {
                    "MIDI"
                } else {
                    "AUDIO"
                };
                let chain: Vec<&str> = self
                    .project
                    .inserts()
                    .filter(|(t, _)| *t == name.as_str())
                    .map(|(_, id)| id)
                    .collect();
                fb.draw_text(370, y + 14, 2, name, if strip.mute { muted } else { ink });
                fb.draw_text(
                    580,
                    y + 18,
                    1,
                    &format!(
                        "[{kind_tag}] Gain {}{}  Pan {:+.2}  Inserts: {}",
                        gain_label(constant_gain(strip)),
                        if strip.mute { " MUTED" } else { "" },
                        strip.pan,
                        if chain.is_empty() {
                            "none".to_string()
                        } else {
                            chain.join(" -> ")
                        }
                    ),
                    if midi_names.contains(name) {
                        cyan
                    } else {
                        mint
                    },
                );
            }
        }
        fb.draw_text(
            354,
            612,
            1,
            &status.chars().take(136).collect::<String>(),
            if status.starts_with("DAW error") {
                gold
            } else {
                ink
            },
        );
    }
}

/// Writes `master.wav`, one `stem-<track>.wav` per stem and, with the saved
/// `song`, `song.daw` into `dir`.
pub(crate) fn write_bounce_wavs(
    bounce: &Bounce,
    song: Option<&[u8]>,
    dir: &Path,
    sources: Option<&daw_io::SharedSources>,
) -> Result<BounceExportSummary, String> {
    ensure_safe_dir(dir, "DAW bounce output")?;
    let master_path = dir.join("master.wav");
    let mut members = vec![(master_path.clone(), bounce.master.as_slice(), "master WAV")];

    let mut stem_paths = Vec::with_capacity(bounce.stems.len());
    let names = stem_names(bounce.stems.iter().map(|(name, _)| name.as_str()));
    for ((_, wav), (track_name, leaf)) in bounce.stems.iter().zip(names) {
        let stem_path = dir.join(leaf);
        members.push((stem_path.clone(), wav.as_slice(), "stem WAV"));
        stem_paths.push((track_name, stem_path));
    }

    let daw_path = match song {
        Some(bytes) => {
            let p = dir.join("song.daw");
            members.push((p.clone(), bytes, "DAW v2 project"));
            Some(p)
        }
        None => None,
    };

    // Render and sync every member off the UI thread. Serialize only the final
    // source check and renames with binding a clip or adopting a project.
    let mut files = crate::background_actions::StagedFiles::default();
    let mut publish = || -> Result<(), String> {
        let mut pending = Vec::new();
        for (path, bytes, label) in &members {
            let tmp = stage_daw_file(&mut files, path, bytes, label)?;
            pending.push((tmp, path));
        }
        files.check("DAW export")?;
        let current = sources.map(daw_io::SharedSources::current);
        if let Some(inputs) = &current {
            inputs.check_outputs(pending.iter().map(|(_, path)| path.as_path()))?;
        }
        for (tmp, path) in pending {
            fs::rename(&tmp, path).map_err(|e| format!("publish {}: {e}", path.display()))?;
            files.published(&tmp);
        }
        Ok(())
    };
    let result = publish();
    files.remove_in(dir);
    result?;

    Ok(BounceExportSummary {
        dir: dir.to_path_buf(),
        master_path,
        stem_paths,
        daw_path,
        master_bytes: bounce.master.len(),
    })
}

/// The gain of a strip without gain automation.
fn constant_gain(strip: &Strip) -> Option<f64> {
    match strip.gain.as_slice() {
        [] => Some(1.0),
        [point] => Some(point.value),
        _ => None,
    }
}

fn gain_label(gain: Option<f64>) -> String {
    match gain {
        None => "auto".into(),
        Some(0.0) => "-inf dB".into(),
        // Adding zero turns -0.0 into 0.0.
        Some(gain) => format!("{:+.1} dB", 20.0 * gain.log10() + 0.0),
    }
}

/// Loads fresh plugin instances and renders every stem plus the master.
pub(crate) fn render_song(project: &Project, insert_paths: &[PathBuf]) -> Result<Bounce, String> {
    let instances = insert_paths
        .iter()
        .map(|path| ClapPluginInstance::load(path).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    project.bounce_chain(instances)
}

/// Reads a regular file of bounded size.
fn read_wav_file(path: &Path) -> Result<Vec<u8>, String> {
    let fail = |e: std::io::Error| format!("cannot read WAV {}: {e}", path.display());
    let too_large = || {
        format!(
            "WAV {} exceeds the {} MiB import limit",
            path.display(),
            MAX_WAV_BYTES / (1024 * 1024)
        )
    };
    let meta = fs::metadata(path).map_err(fail)?;
    if !meta.is_file() {
        return Err(format!("WAV path {} is not a file", path.display()));
    }
    if meta.len() > MAX_WAV_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_WAV_BYTES + 1).read_to_end(&mut bytes))
        .map_err(fail)?;
    if bytes.len() as u64 > MAX_WAV_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

fn decode_take_wav(wav: &[u8]) -> Result<AudioBuffer, String> {
    mediaio::wav::decode_wav(wav, &DecodeLimits::standard_4k()).map_err(|e| e.to_string())
}

/// Converts decoded 48 kHz WAV audio to the project's stereo PCM16 frames.
fn wav_take_frames(wav: &AudioBuffer) -> Result<Vec<[i16; 2]>, String> {
    if wav.sample_rate != DAW_SAMPLE_RATE {
        return Err(format!(
            "unsupported sample rate {} Hz (convert the file to {DAW_SAMPLE_RATE} Hz)",
            wav.sample_rate
        ));
    }
    stereo_frames(wav, sample_to_pcm16)
}

/// Splits mono or stereo audio into stereo frames, converting each sample.
fn stereo_frames<T: Copy>(
    wav: &AudioBuffer,
    convert: fn(AudioSampleFormat, &[u8]) -> Result<T, String>,
) -> Result<Vec<[T; 2]>, String> {
    let channels = usize::from(wav.channels);
    if !(1..=2).contains(&channels) {
        return Err(format!(
            "unsupported channel count {channels} (expected mono or stereo)"
        ));
    }
    let width = wav.format.bytes_per_sample();
    let count = wav.data.len() / (width * channels);
    if count == 0 {
        return Err("the file contains no audio".into());
    }
    if count as u64 * u64::from(DAW_SAMPLE_RATE)
        > MAX_TAKE_FRAMES as u64 * u64::from(wav.sample_rate)
    {
        return Err("the audio is longer than the 10 minute song limit".into());
    }
    wav.data
        .chunks_exact(width * channels)
        .map(|frame| {
            let left = convert(wav.format, &frame[..width])?;
            let right = if channels == 2 {
                convert(wav.format, &frame[width..])?
            } else {
                left
            };
            Ok([left, right])
        })
        .collect()
}

/// Converts one little-endian sample to full scale ±1 without rounding.
fn sample_to_f64(format: AudioSampleFormat, bytes: &[u8]) -> Result<f64, String> {
    Ok(match (format, bytes) {
        (AudioSampleFormat::U8, &[a]) => (f64::from(a) - 128.0) / 128.0,
        (AudioSampleFormat::I16, &[a, b]) => f64::from(i16::from_le_bytes([a, b])) / 32_768.0,
        // The three bytes fill the top of an `i32`, so both share its scale.
        (AudioSampleFormat::I24, &[a, b, c]) => {
            f64::from(i32::from_le_bytes([0, a, b, c])) / 2_147_483_648.0
        }
        (AudioSampleFormat::I32, &[a, b, c, d]) => {
            f64::from(i32::from_le_bytes([a, b, c, d])) / 2_147_483_648.0
        }
        (AudioSampleFormat::F32, &[a, b, c, d]) => {
            let v = f32::from_le_bytes([a, b, c, d]);
            if !v.is_finite() {
                return Err("the file contains non-finite float samples".into());
            }
            f64::from(v)
        }
        _ => return Err("sample size does not match the WAV format".into()),
    })
}

/// Converts one little-endian sample to PCM16, rounding to nearest.
fn sample_to_pcm16(format: AudioSampleFormat, bytes: &[u8]) -> Result<i16, String> {
    let narrow = |v: i64, shift: u32| ((v + (1 << (shift - 1))) >> shift).min(32_767) as i16;
    Ok(match (format, bytes) {
        (AudioSampleFormat::U8, &[a]) => (i16::from(a) - 128) << 8,
        (AudioSampleFormat::I16, &[a, b]) => i16::from_le_bytes([a, b]),
        (AudioSampleFormat::I24, &[a, b, c]) => {
            narrow(i64::from(i32::from_le_bytes([0, a, b, c]) >> 8), 8)
        }
        (AudioSampleFormat::I32, &[a, b, c, d]) => {
            narrow(i64::from(i32::from_le_bytes([a, b, c, d])), 16)
        }
        (AudioSampleFormat::F32, &[a, b, c, d]) => {
            let v = f32::from_le_bytes([a, b, c, d]);
            if !v.is_finite() {
                return Err("the file contains non-finite float samples".into());
            }
            (f64::from(v) * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
        }
        _ => return Err("sample size does not match the WAV format".into()),
    })
}

/// Default output for song playback. Opened, fed and dropped on one thread.
#[cfg(target_os = "linux")]
struct SongOutput {
    inner: audio_device::backend::Playback,
    scratch: Vec<f32>,
}

#[cfg(target_os = "linux")]
impl SongOutput {
    /// Four chunks, ~171 ms.
    const RING_FRAMES: usize = 4 * SONG_CHUNK_FRAMES;

    fn open() -> Result<Self, String> {
        let mut cfg = audio_device::config::default_profile().map_err(|e| e.to_string())?;
        cfg.sample_rate = DAW_SAMPLE_RATE;
        cfg.channels = 2;
        cfg.ring_capacity_frames = Self::RING_FRAMES;
        Ok(Self {
            inner: audio_device::backend::Playback::open(&cfg)?,
            scratch: Vec::new(),
        })
    }

    /// Queues `frames`, or returns `false` while the device queue is full.
    fn try_write(&mut self, frames: &[[i16; 2]]) -> Result<bool, String> {
        if self.inner.is_device_lost() {
            return Err("the audio device was lost".into());
        }
        if self.inner.writable_frames() < frames.len() {
            return Ok(false);
        }
        self.scratch.clear();
        self.scratch.extend(
            frames
                .as_flattened()
                .iter()
                .map(|&v| f32::from(v) / 32_768.0),
        );
        self.inner.write_paused(&self.scratch)?;
        Ok(true)
    }

    /// Starts the device once the first chunks are queued.
    fn start(&mut self) -> Result<(), String> {
        self.inner.start()
    }

    fn played_frames(&self) -> u64 {
        self.inner.frames_written()
    }

    fn driver(&self) -> String {
        "sdl3".into()
    }

    fn underflows(&self) -> u64 {
        self.inner.underflows()
    }

    /// Plays out the queue, then returns the driver name and underflow count.
    fn finish(self) -> Result<(String, u64), String> {
        let evidence = self.inner.finish(SONG_DRAIN_TIMEOUT)?;
        Ok((evidence.driver, evidence.ring_underflows))
    }
}

/// Default output for song playback. Opened, fed and dropped on one thread.
#[cfg(not(target_os = "linux"))]
struct SongOutput {
    inner: crate::studio_audio::StudioAudioOut,
    started: Option<Instant>,
}

#[cfg(not(target_os = "linux"))]
impl SongOutput {
    /// `StudioAudioOut` queues up to four writes and refuses more until one finishes.
    const QUEUED_WRITES: usize = 4;

    fn open() -> Result<Self, String> {
        let inner = crate::studio_audio::StudioAudioOut::try_open(DAW_SAMPLE_RATE, 2)?;
        if !inner.is_active() {
            return Err("this platform has no audio output backend".into());
        }
        Ok(Self {
            inner,
            started: None,
        })
    }

    /// Queues `frames`, or returns `false` while the device queue is full.
    fn try_write(&mut self, frames: &[[i16; 2]]) -> Result<bool, String> {
        let queued = self.inner.write_pcm16(frames.as_flattened());
        if queued {
            self.started.get_or_insert_with(Instant::now);
        }
        Ok(queued)
    }

    /// The first write already started the device.
    fn start(&mut self) -> Result<(), String> {
        Ok(())
    }

    /// Wall-clock estimate, bounded by what the device queue can still hold.
    fn played_frames(&self) -> u64 {
        let submitted = self.inner.frames_submitted();
        let queue = (Self::QUEUED_WRITES * SONG_CHUNK_FRAMES) as u64;
        let elapsed = self.started.map_or(0.0, |at| at.elapsed().as_secs_f64());
        ((elapsed * f64::from(DAW_SAMPLE_RATE)) as u64)
            .clamp(submitted.saturating_sub(queue), submitted)
    }

    fn driver(&self) -> String {
        "winmm".into()
    }

    /// `StudioAudioOut` does not report underflows.
    fn underflows(&self) -> u64 {
        0
    }

    /// Plays out the queue. Once a full queue of silence has been accepted,
    /// every song chunk ahead of it has left the device.
    fn finish(mut self) -> Result<(String, u64), String> {
        let silence = [[0_i16; 2]; SONG_CHUNK_FRAMES];
        let begun = Instant::now();
        for _ in 0..Self::QUEUED_WRITES {
            while !self.try_write(&silence)? {
                if begun.elapsed() >= SONG_DRAIN_TIMEOUT {
                    return Err("the audio device did not finish playing".into());
                }
                std::thread::sleep(SONG_POLL);
            }
        }
        Ok((self.driver(), self.underflows()))
    }
}

/// What the playback thread plays.
enum SongSource {
    Bounced(Arc<Bounce>),
    Render(Arc<Project>, Vec<PathBuf>),
}

#[derive(Default)]
struct SongProgress {
    state: SongState,
    /// The thread is in an uninterruptible offline render, with no device open.
    rendering: bool,
    /// Song frame being played.
    frame: usize,
    /// A render made for this playback, for the workspace to keep.
    bounce: Option<Arc<Bounce>>,
    report: Option<LivePlayReport>,
}

#[derive(Default)]
struct SongShared {
    stop: AtomicBool,
    progress: Mutex<SongProgress>,
}

impl SongShared {
    fn progress(&self) -> MutexGuard<'_, SongProgress> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// Handle to one playback thread. Dropping it stops playback.
struct SongPlayback {
    shared: Arc<SongShared>,
    worker: Option<JoinHandle<()>>,
}

impl SongPlayback {
    fn spawn(source: SongSource, start_frame: usize) -> Result<Self, String> {
        let shared = Arc::new(SongShared::default());
        *shared.progress() = SongProgress {
            state: SongState::Starting,
            rendering: matches!(source, SongSource::Render(..)),
            frame: start_frame,
            ..SongProgress::default()
        };
        let thread_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("daw-song".into())
            .spawn(move || {
                let end = play_song_source(&thread_shared, source, start_frame);
                let mut progress = thread_shared.progress();
                progress.state = match end {
                    Ok(state) => state,
                    Err(error) => SongState::Failed(error),
                };
            })
            .map_err(|e| format!("cannot start the playback thread: {e}"))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    fn state(&self) -> SongState {
        // Read the thread status first: a finished thread has stored its state.
        let ended = self.worker.as_ref().is_none_or(JoinHandle::is_finished);
        let state = self.shared.progress().state.clone();
        if ended && state.is_active() {
            return SongState::Failed("the playback thread ended unexpectedly".into());
        }
        state
    }

    /// Returns whether playback was active. The device is closed on return.
    fn stop(&mut self) -> bool {
        let active = self.state().is_active();
        self.shared.stop.store(true, Ordering::Release);
        // A render cannot be interrupted. Leave it to end by itself: it sees the
        // stop request before it could open a device.
        let rendering = {
            let mut progress = self.shared.progress();
            if active && progress.rendering {
                progress.state = SongState::Stopped;
            }
            progress.rendering
        };
        if let Some(worker) = self.worker.take()
            && !rendering
            && worker.join().is_err()
        {
            self.shared.progress().state =
                SongState::Failed("the playback thread ended unexpectedly".into());
        }
        active
    }
}

impl Drop for SongPlayback {
    fn drop(&mut self) {
        self.stop();
    }
}

fn play_song_source(
    shared: &SongShared,
    source: SongSource,
    start_frame: usize,
) -> Result<SongState, String> {
    let bounce = match source {
        SongSource::Bounced(bounce) => bounce,
        SongSource::Render(project, insert_paths) => {
            let rendered = render_song(&project, &insert_paths);
            drop(project);
            let mut progress = shared.progress();
            // `stop` sets its request before taking this lock, so either it is
            // seen here or `stop` sees `rendering == false` and joins.
            if shared.stop_requested() {
                return Ok(SongState::Stopped);
            }
            progress.rendering = false;
            let bounce = Arc::new(rendered?);
            progress.bounce = Some(Arc::clone(&bounce));
            bounce
        }
    };
    let (_, pcm) = daw::decode_pcm16_wav(&bounce.master).map_err(|e| e.to_string())?;
    drop(bounce);
    let song = pcm
        .get(start_frame..)
        .filter(|song| !song.is_empty())
        .ok_or("the playhead is past the song end")?;
    if shared.stop_requested() {
        return Ok(SongState::Stopped);
    }
    let output =
        SongOutput::open().map_err(|e| format!("no audio output device is available: {e}"))?;
    stream_song(shared, output, song, start_frame)
}

fn stream_song(
    shared: &SongShared,
    mut output: SongOutput,
    song: &[[i16; 2]],
    start_frame: usize,
) -> Result<SongState, String> {
    let report = |blocks, frames, driver, underflows| LivePlayReport {
        blocks,
        frames,
        xruns: underflows,
        driver,
        ring_underflows: underflows,
        clean_continuity: underflows == 0,
    };
    let mut chunks = song.chunks(SONG_CHUNK_FRAMES).peekable();
    let mut blocks = 0;
    let mut last_progress = Instant::now();
    while let Some(&chunk) = chunks.peek() {
        if shared.stop_requested() {
            let played = output.played_frames();
            shared.progress().report =
                Some(report(blocks, played, output.driver(), output.underflows()));
            return Ok(SongState::Stopped);
        }
        if output.try_write(chunk)? {
            chunks.next();
            blocks += 1;
            last_progress = Instant::now();
            continue;
        }
        // The queue is full, so the device has a cushion to start with.
        output.start()?;
        {
            let mut progress = shared.progress();
            progress.state = SongState::Playing;
            progress.frame = start_frame + output.played_frames() as usize;
        }
        if last_progress.elapsed() >= SONG_STALL_TIMEOUT {
            return Err("the audio device stopped accepting audio".into());
        }
        std::thread::sleep(SONG_POLL);
    }
    output.start()?;
    shared.progress().state = SongState::Playing;
    let (driver, underflows) = output.finish()?;
    let mut progress = shared.progress();
    progress.frame = start_frame + song.len();
    progress.report = Some(report(blocks, song.len() as u64, driver, underflows));
    Ok(SongState::Finished)
}

fn midi_clip_to_project_notes(clip: &MidiClip, bpm: f64) -> Result<Vec<Note>, String> {
    if !bpm.is_finite() || !(20.0..=300.0).contains(&bpm) {
        return Err(format!("invalid BPM {bpm}"));
    }
    if clip.ticks_per_beat == 0 {
        return Err("MidiClip ticks_per_beat must be > 0".into());
    }
    let ticks_per_sec = f64::from(clip.ticks_per_beat) * (bpm / 60.0);
    let sr = f64::from(DAW_SAMPLE_RATE);
    let mut out = Vec::with_capacity(clip.notes.len());
    for n in &clip.notes {
        let start_frame = ((n.start_tick as f64 / ticks_per_sec) * sr).round() as i64;
        let len_frames = (((n.duration_ticks as f64 / ticks_per_sec) * sr).round() as i64).max(1);
        out.push(Note {
            tick: samples_to_time(start_frame)?.0,
            length: samples_to_time(len_frames)?.0,
            pitch: u64::from(n.pitch),
            velocity: u64::from(n.velocity),
        });
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
fn collect_linux_so_plugins(
    dir: &Path,
    depth: usize,
    visited_dirs: &mut HashSet<PathBuf>,
    seen_canon: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    if depth > MAX_DISCOVERY_DEPTH {
        return;
    }
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return;
    }
    let Ok(canon_dir) = fs::canonicalize(dir) else {
        return;
    };
    if !canon_dir.is_dir() || !visited_dirs.insert(canon_dir) {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
    entries.sort();
    for entry in entries {
        let Ok(meta) = fs::symlink_metadata(&entry) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if entry.extension().and_then(|e| e.to_str()) == Some("so") && meta.is_file() {
            let real = fs::canonicalize(&entry).unwrap_or_else(|_| entry.clone());
            if seen_canon.insert(real) {
                out.push(entry);
            }
        } else if meta.is_dir() {
            collect_linux_so_plugins(&entry, depth + 1, visited_dirs, seen_canon, out);
        }
    }
}

/// The sanitized leaves are ASCII. Reserve portable, case-insensitive keys
/// for all literal leaves first, including those resembling a generated suffix.
pub(crate) fn stem_names<'a>(names: impl Iterator<Item = &'a str>) -> Vec<(String, PathBuf)> {
    let stems: Vec<_> = names
        .enumerate()
        .map(|(i, name)| (name, sanitize_stem_filename(name, i)))
        .collect();
    let mut reserved: HashSet<_> = stems
        .iter()
        .map(|(_, name)| name.to_ascii_lowercase())
        .collect();
    let mut seen = HashSet::new();
    stems
        .into_iter()
        .enumerate()
        .map(|(i, (track, mut name))| {
            let key = name.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                let mut suffix = i;
                while !reserved.insert(format!("{key}-{suffix}")) {
                    suffix += 1;
                }
                name = format!("{name}-{suffix}");
            }
            (track.to_owned(), PathBuf::from(format!("stem-{name}.wav")))
        })
        .collect()
}

fn sanitize_stem_filename(name: &str, idx: usize) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_') {
        format!("track_{idx}")
    } else {
        cleaned
    }
}

fn ensure_safe_dir(dir: &Path, label: &str) -> Result<(), String> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let mut cur = PathBuf::new();
    for comp in dir.components() {
        cur.push(comp);
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => continue,
            Component::ParentDir | Component::Normal(_) => {}
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "refusing symlinked {label} directory {}",
                    cur.display()
                ));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(format!("{label} path {} is not a directory", cur.display()));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Err(create_err) = fs::create_dir(&cur)
                    && create_err.kind() != std::io::ErrorKind::AlreadyExists
                {
                    return Err(format!(
                        "failed to create {label} dir {}: {create_err}",
                        cur.display()
                    ));
                }
            }
            Err(e) => {
                return Err(format!(
                    "failed to inspect {label} dir {}: {e}",
                    cur.display()
                ));
            }
        }
    }
    Ok(())
}

fn write_bytes_atomic_safe(path: &Path, bytes: &[u8], label: &str) -> Result<(), String> {
    let mut files = crate::background_actions::StagedFiles::default();
    let result = stage_daw_file(&mut files, path, bytes, label).and_then(|tmp| {
        files.check(label)?;
        fs::rename(&tmp, path).map_err(|e| format!("write {label} {}: {e}", path.display()))?;
        files.published(&tmp);
        Ok(())
    });
    if let Some(dir) = path.parent() {
        files.remove_in(dir);
    }
    result
}

fn stage_daw_file(
    files: &mut crate::background_actions::StagedFiles,
    path: &Path,
    bytes: &[u8],
    label: &str,
) -> Result<PathBuf, String> {
    let name = path
        .file_name()
        .ok_or_else(|| format!("missing file name for {label}"))?;
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || meta.is_dir())
    {
        return Err(format!("refusing unsafe {label} target {}", path.display()));
    }
    let seq = SAFE_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        ".{}.{}.{seq}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let file = files
        .create(&tmp)
        .map_err(|e| format!("stage {label} {}: {e}", tmp.display()))?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("write {label} {}: {e}", path.display()))?;
    Ok(tmp)
}

/// A valid, unused track name from the file stem (`daw::project` allows 64 bytes).
fn take_name_for(path: &Path, used: &[String]) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut base = String::new();
    for c in stem.trim().chars().filter(|c| !c.is_control()) {
        if base.len() + c.len_utf8() > 56 {
            break;
        }
        base.push(c);
    }
    if base.trim().is_empty() {
        base = "Take".into();
    }
    let mut name = base.clone();
    let mut n = 2;
    while used.contains(&name) {
        name = format!("{base}_{n}");
        n += 1;
    }
    name
}

fn demo_drum_frames(seconds: usize) -> Vec<[i16; 2]> {
    let rate = DAW_SAMPLE_RATE as usize;
    (0..seconds * rate)
        .map(|i| {
            let k = (i % (rate / 2)) as f64 / rate as f64;
            let v = (std::f64::consts::TAU * 60.0 * k).sin() * (-k * 18.0).exp() * 0.35;
            let c = (v * 32768.0).round() as i16;
            [c, c]
        })
        .collect()
}

fn demo_midi_clip() -> MidiClip {
    let mut clip = MidiClip::new(480);
    for (bar, pitch) in [(0u64, 60u8), (1, 64), (2, 67), (3, 72)] {
        let _ = clip.add_note(daw::MidiNote {
            pitch,
            velocity: 92,
            start_tick: bar * 480,
            duration_ticks: 420,
        });
    }
    clip
}

impl DesktopStudioApp {
    fn require_audio_for_daw(&self) -> Result<(), String> {
        if self.active_studio != StudioId::Audio
            || self.workspace.active_mode != StudioMode::Audio
            || self.playtest.is_some()
        {
            return Err("Switch to Audio Studio first".into());
        }
        Ok(())
    }

    pub(super) fn showing_daw_workspace(&self) -> bool {
        self.daw_ws.is_some() && !self.showing_mix() && self.require_audio_for_daw().is_ok()
    }

    /// Publishes the master of a background bounce once it has finished.
    fn publish_finished_bounce(&mut self) {
        if !self.daw_io.publish_master {
            return;
        }
        let Some(ws) = &mut self.daw_ws else {
            self.daw_io.publish_master = false;
            return;
        };
        match ws.poll_bounce() {
            BounceState::Running => {}
            BounceState::Finished => {
                self.daw_io.publish_master = false;
                // The bounce exists, so this only copies it.
                if let Ok(uri) = ws.publish_master_to_asset_db(&mut self.workspace.context.doc.db) {
                    self.workspace.context.selected_uri = Some(uri);
                }
            }
            // Edited since, or failed. `bounce_state` keeps the reason.
            BounceState::Idle | BounceState::Failed(_) => self.daw_io.publish_master = false,
        }
    }

    pub(super) fn sync_daw_ui_summary(&mut self) {
        self.publish_finished_bounce();
        self.workspace.interactive.daw_ui = match &mut self.daw_ws {
            Some(ws) => {
                ws.poll_playback();
                ws.poll_bounce();
                ws.ui_summary()
            }
            None => DawUiSummary::default(),
        };
    }

    /// Opens (or returns) the Audio Studio Live DAW v2 workspace.
    pub fn open_daw_workspace(&mut self) -> Result<&mut DawWorkspace, String> {
        self.require_audio_for_daw()?;
        if self.mix.is_some() {
            return Err("Close Offline Mix before opening DAW v2 Workspace".into());
        }
        if self.daw_ws.is_none() {
            let mut ws = DawWorkspace::new(8.0)?;
            let _ = ws.set_undo_capacity(self.document_undo.daw_capacity());
            let _ = ws.set_undo_memory_budget_bytes(self.document_undo.daw_memory_budget_bytes());
            self.daw_ws = Some(Box::new(ws));
        }
        self.sync_daw_ui_summary();
        self.mode_status = "DAW v2 Workspace ready (48 kHz stereo)".into();
        Ok(self.daw_ws.as_deref_mut().expect("daw workspace open"))
    }

    pub fn daw_workspace(&self) -> Option<&DawWorkspace> {
        self.daw_ws.as_deref()
    }

    pub fn daw_workspace_mut(&mut self) -> Option<&mut DawWorkspace> {
        self.daw_ws.as_deref_mut()
    }

    pub fn close_daw_workspace(&mut self) -> Result<(), String> {
        self.require_audio_for_daw()?;
        self.publish_finished_bounce();
        self.daw_ws = None;
        self.sync_daw_ui_summary();
        self.mode_status = "Returned to Audio pattern".into();
        Ok(())
    }

    /// Imports a WAV file at the song start of the open DAW v2 workspace, on a
    /// track named after the file, converting it to 48 kHz if needed. Returns the
    /// status message.
    pub fn import_daw_wav(&mut self, path: &Path) -> Result<String, String> {
        self.require_audio_for_daw()?;
        let ws = self
            .daw_ws
            .as_deref_mut()
            .ok_or("Open DAW v2 Workspace first")?;
        let name = take_name_for(path, &ws.track_names());
        let ResampledImportReport {
            take: report,
            source_rate,
        } = ws.import_wav_file_resampled(&name, Time(0), path)?;
        self.sync_daw_ui_summary();
        self.mode_status = format!(
            "Imported '{}' ({:.1} s{}{})",
            report.track,
            report.frames as f64 / f64::from(DAW_SAMPLE_RATE),
            if source_rate == DAW_SAMPLE_RATE {
                String::new()
            } else {
                format!(", converted from {source_rate} Hz")
            },
            if report.extended_song {
                ", song extended"
            } else {
                ""
            }
        );
        Ok(self.mode_status.clone())
    }

    /// Starts exporting the open song's master and stem WAVs plus `song.daw`
    /// into `dir` on the background pool. Returns the job id.
    pub fn start_daw_export(&mut self, dir: &Path) -> Result<u64, String> {
        self.require_audio_for_daw()?;
        self.check_daw_export_sources(dir)?;
        *self.daw_io.sources.current() = self.export_sources();
        let ws = self
            .daw_ws
            .as_deref_mut()
            .ok_or("Open DAW v2 Workspace first")?;
        let id = ws.start_export_with_sources(
            &mut self.bg_pool,
            dir,
            true,
            Some(self.daw_io.sources.clone()),
        )?;
        self.sync_daw_ui_summary();
        self.mode_status = format!("Exporting WAVs to {}", dir.display());
        Ok(id)
    }

    /// Stops recording and adds the take under an unused name.
    fn finish_daw_recording(&mut self) -> Result<String, String> {
        let ws = self
            .daw_ws
            .as_deref_mut()
            .ok_or("Open DAW v2 Workspace first")?;
        let name = take_name_for(Path::new("Recording"), &ws.track_names());
        let report = ws.finish_recording(&name)?;
        let mut status = format!(
            "Recorded '{}' ({:.1} s)",
            report.track,
            report.frames as f64 / f64::from(DAW_SAMPLE_RATE)
        );
        if report.dropped_frames > 0 {
            status.push_str(&format!(", {} frames lost", report.dropped_frames));
        }
        if let Some(error) = report.device_error {
            status.push_str(&format!(", ended early: {error}"));
        }
        Ok(status)
    }

    pub(super) fn daw_action(&mut self, action: DawAction) -> Result<(), String> {
        self.require_audio_for_daw()?;
        match action {
            DawAction::Open => {
                let _ = self.open_daw_workspace()?;
                return Ok(());
            }
            DawAction::Close => {
                return self.close_daw_workspace();
            }
            _ => {}
        }
        let ws = self
            .daw_ws
            .as_deref_mut()
            .ok_or("Open DAW v2 Workspace first")?;
        let status = match action {
            DawAction::Open | DawAction::Close => unreachable!(),
            DawAction::AddDemoTake => {
                let idx = ws.track_names().len() + 1;
                let name = format!("Take_{idx}");
                ws.record_audio_take(&name, Time(0), &demo_drum_frames(2))?;
                format!("Added audio take '{name}' (2 s)")
            }
            DawAction::AddMidiClip => {
                let idx = ws.midi_track_count() + 1;
                let name = format!("Keys_{idx}");
                let bpm = ws.bpm();
                let count = ws.add_midi_clip(&name, &demo_midi_clip(), bpm)?;
                format!("Added MIDI clip '{name}' ({count} notes)")
            }
            DawAction::ScanPlugins => {
                let found = ws.discover_standard_plugins();
                format!("Discovered {} CLAP plugin(s)", found.len())
            }
            DawAction::SelectNextTrack => {
                let count = ws.track_names().len();
                if count == 0 {
                    "No tracks in v2 song yet".into()
                } else {
                    ws.selected_track = (ws.selected_track + 1) % count;
                    let names = ws.track_names();
                    format!("Selected DAW track '{}'", names[ws.selected_track])
                }
            }
            DawAction::ToggleMasterMute => {
                let gain = ws.master_gain;
                let next_mute = !ws.master_mute;
                ws.set_master(gain, next_mute)?;
                if next_mute {
                    "Master muted".into()
                } else {
                    "Master unmuted".into()
                }
            }
            DawAction::Bounce => {
                ws.start_bounce(&mut self.bg_pool)?;
                self.daw_io.publish_master = true;
                "Bouncing song in the background".into()
            }
            DawAction::ExportWavs => {
                let dir = foundation::native::resolve_scratch_dir(None).join("daw-export");
                self.start_daw_export(&dir)?;
                return Ok(());
            }
            DawAction::ToggleRecord => match ws.recording_state() {
                RecordState::Idle | RecordState::Failed(_) => {
                    let at = ws.playhead_position();
                    ws.start_recording(at)?;
                    "Recording from the default input".into()
                }
                RecordState::Starting
                | RecordState::Recording { .. }
                | RecordState::Stopped { .. } => self.finish_daw_recording()?,
            },
            DawAction::ToggleTrackMute => {
                let name = ws.selected_track_name()?;
                let mute = !ws.strip_mute(&name)?;
                ws.set_strip_mute(&name, mute)?;
                format!("{} '{name}'", if mute { "Muted" } else { "Unmuted" })
            }
            DawAction::TrackGainDown | DawAction::TrackGainUp => {
                let name = ws.selected_track_name()?;
                let step = if action == DawAction::TrackGainUp {
                    GAIN_STEP_DB
                } else {
                    -GAIN_STEP_DB
                };
                let gain = ws.nudge_strip_gain(&name, step)?;
                format!("'{name}' gain {}", gain_label(Some(gain)))
            }
            DawAction::PlayOffline => {
                let rep = ws.play_offline(DAW_SAMPLE_RATE as usize, DEFAULT_BLOCK_FRAMES)?;
                format!(
                    "Offline play: {} blocks, {} frames, {} xruns",
                    rep.blocks, rep.frames, rep.xruns
                )
            }
            DawAction::PlayLive => {
                if ws.stop_song() {
                    "Song stopped".into()
                } else {
                    ws.play_song()?;
                    let seconds = ws.duration().0 as f64 / timeline::time::TICKS_PER_SECOND as f64;
                    format!("Playing song ({seconds:.1} s)")
                }
            }
            DawAction::Undo => {
                if ws.undo()? {
                    format!("DAW undo (undo={} redo={})", ws.undo_len(), ws.redo_len())
                } else {
                    "Nothing to undo in DAW".into()
                }
            }
            DawAction::Redo => {
                if ws.redo()? {
                    format!("DAW redo (undo={} redo={})", ws.undo_len(), ws.redo_len())
                } else {
                    "Nothing to redo in DAW".into()
                }
            }
        };
        self.sync_daw_ui_summary();
        self.mode_status = status;
        Ok(())
    }

    pub(super) fn daw_command(&mut self, line: &str) -> Result<String, String> {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        // Paths and track names may contain spaces.
        let rest = line
            .trim()
            .split_once(char::is_whitespace)
            .map_or("", |(_, rest)| rest.trim());
        match tokens.as_slice() {
            ["query", "daw"] => {
                self.sync_daw_ui_summary();
                let song = self
                    .daw_ws
                    .as_ref()
                    .map_or(SongState::Idle, |ws| ws.song_state());
                let error = match &song {
                    SongState::Failed(error) => format!(" playback_error={error:?}"),
                    _ => String::new(),
                };
                let (bounce, record) = self
                    .daw_ws
                    .as_ref()
                    .map(|ws| (ws.bounce_state(), ws.recording_state()))
                    .unwrap_or_default();
                let bounce_error = match &bounce {
                    BounceState::Failed(error) => format!(" bounce_error={error:?}"),
                    _ => String::new(),
                };
                let record_error = match &record {
                    RecordState::Failed(error) => format!(" record_error={error:?}"),
                    _ => String::new(),
                };
                let summary = &self.workspace.interactive.daw_ui;
                Ok(format!(
                    "active={} tracks={} midi={} inserts={} plugins={} master_bytes={} playback={}{error} bounce={}{bounce_error} record={}{record_error}",
                    summary.active,
                    summary.track_count,
                    summary.midi_track_count,
                    summary.insert_count,
                    summary.discovered_plugins,
                    summary.last_master_bytes,
                    song.label(),
                    bounce.label(),
                    record.label()
                ))
            }
            ["daw_open"] => {
                self.select_studio(StudioId::Audio);
                let _ = self.open_daw_workspace()?;
                Ok("daw_v2_open".into())
            }
            ["daw_close"] => {
                self.close_daw_workspace()?;
                Ok("daw_v2_closed".into())
            }
            ["daw_add_take"] => {
                self.daw_action(DawAction::AddDemoTake)?;
                Ok(self.mode_status.clone())
            }
            ["daw_add_midi"] => {
                self.daw_action(DawAction::AddMidiClip)?;
                Ok(self.mode_status.clone())
            }
            ["daw_scan_plugins"] => {
                self.daw_action(DawAction::ScanPlugins)?;
                Ok(self.mode_status.clone())
            }
            // Later script lines use the result, so scripts wait for it.
            ["daw_bounce"] => {
                self.require_audio_for_daw()?;
                let ws = self
                    .daw_ws
                    .as_deref_mut()
                    .ok_or("Open DAW v2 Workspace first")?;
                let bounce = ws.bounce()?;
                self.mode_status = format!(
                    "Bounced v2 master ({} B, {} stems)",
                    bounce.master.len(),
                    bounce.stems.len()
                );
                self.daw_io.publish_master = true;
                self.sync_daw_ui_summary();
                Ok(self.mode_status.clone())
            }
            ["daw_import", _, ..] => self.import_daw_wav(Path::new(rest)),
            ["daw_export", _, ..] => {
                self.require_audio_for_daw()?;
                self.check_daw_export_sources(Path::new(rest))?;
                let ws = self
                    .daw_ws
                    .as_deref_mut()
                    .ok_or("Open DAW v2 Workspace first")?;
                let export = ws.export_bounce_wavs(Path::new(rest), true)?;
                self.sync_daw_ui_summary();
                self.mode_status = format!(
                    "Exported {} WAV files to {}",
                    export.stem_paths.len() + 1,
                    export.dir.display()
                );
                Ok(self.mode_status.clone())
            }
            ["daw_track_gain", _, .., value] => {
                let gain: f64 = value
                    .parse()
                    .map_err(|_| format!("invalid track gain '{value}'"))?;
                let name = rest[..rest.len() - value.len()].trim_end();
                let ws = self
                    .daw_ws
                    .as_deref_mut()
                    .ok_or("Open DAW v2 Workspace first")?;
                ws.set_strip_gain(name, gain)?;
                self.sync_daw_ui_summary();
                Ok(format!("'{name}' gain {}", gain_label(Some(gain))))
            }
            ["daw_track_mute", _, .., value @ ("on" | "off")] => {
                let name = rest[..rest.len() - value.len()].trim_end();
                let ws = self
                    .daw_ws
                    .as_deref_mut()
                    .ok_or("Open DAW v2 Workspace first")?;
                ws.set_strip_mute(name, *value == "on")?;
                self.sync_daw_ui_summary();
                Ok(format!("'{name}' mute {value}"))
            }
            ["daw_record"] => {
                self.daw_action(DawAction::ToggleRecord)?;
                Ok(self.mode_status.clone())
            }
            ["daw_play_offline"] => {
                self.daw_action(DawAction::PlayOffline)?;
                Ok(self.mode_status.clone())
            }
            ["daw_play_live"] => {
                self.daw_action(DawAction::PlayLive)?;
                Ok(self.mode_status.clone())
            }
            ["daw_undo"] => {
                self.daw_action(DawAction::Undo)?;
                Ok(self.mode_status.clone())
            }
            ["daw_redo"] => {
                self.daw_action(DawAction::Redo)?;
                Ok(self.mode_status.clone())
            }
            ["daw_save", path] => {
                self.export_sources().check_outputs([Path::new(path)])?;
                let ws = self
                    .daw_ws
                    .as_deref_mut()
                    .ok_or("Open DAW v2 Workspace first")?;
                let bytes = ws.save_daw_file(Path::new(path))?;
                self.sync_daw_ui_summary();
                Ok(format!("saved {bytes} bytes"))
            }
            ["daw_load", path] => {
                self.select_studio(StudioId::Audio);
                let ws = self.open_daw_workspace()?;
                let fmt = ws.load_daw_file(Path::new(path))?;
                self.sync_daw_ui_summary();
                Ok(format!("loaded {fmt:?}"))
            }
            _ => Err(format!("unknown DAW command: {line}")),
        }
    }
}

fn strip_heap_bytes(strip: &Strip) -> usize {
    (strip.gain.len() + strip.send.len()) * std::mem::size_of::<Point>()
}

fn track_send_bytes(send: &TrackSend) -> usize {
    std::mem::size_of::<TrackSend>()
        + send.track.len()
        + send.bus.len()
        + send.automation.len() * std::mem::size_of::<Point>()
}

fn point_eq_exact(a: &Point, b: &Point) -> bool {
    a.tick == b.tick && a.value.to_bits() == b.value.to_bits()
}

fn strip_eq_exact(a: &Strip, b: &Strip) -> bool {
    a.pan.to_bits() == b.pan.to_bits()
        && a.mute == b.mute
        && a.delay_samples == b.delay_samples
        && a.feedback.to_bits() == b.feedback.to_bits()
        && a.gain.len() == b.gain.len()
        && a.gain
            .iter()
            .zip(&b.gain)
            .all(|(x, y)| point_eq_exact(x, y))
        && a.send.len() == b.send.len()
        && a.send
            .iter()
            .zip(&b.send)
            .all(|(x, y)| point_eq_exact(x, y))
}

fn notes_eq_exact(a: &[Note], b: &[Note]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.tick == y.tick
                && x.length == y.length
                && x.pitch == y.pitch
                && x.velocity == y.velocity
        })
}

/// Canonical `BSDAW1LE` / `BSDAW2LE` wire codec mirroring `daw::project::storage`
/// so `DawWorkspace` can decode loaded `.daw` files into shared `AudioSampleBuffer`s
/// and materialize exact `daw::Project` instances when undoing/redoing structural
/// track additions or removals.
mod daw_wire {
    use std::sync::Arc;

    use daw::project::{Bus, Event, Format, Note, Strip, TrackSend};
    use foundation::sha256::sha256;
    use reflect::{
        desc::Reflect,
        limits::Limits,
        macros::Field,
        text::{load_text, save_text},
    };
    use timeline::time::Time;

    use super::{
        AudioSampleBuffer, DawArrangement, DawInsertRecord, DawMidiRecord, DawTakeRecord,
        LayeredTakeAudio,
    };

    const MAGIC_V1: &[u8; 8] = b"BSDAW1LE";
    const MAGIC_V2: &[u8; 8] = b"BSDAW2LE";
    const MAGIC_AUX: &[u8; 8] = b"BSDAWAUX";
    const LIMITS_V1: Limits = Limits {
        max_text_file_bytes: 1024 * 1024,
        max_list_length: 256,
        max_nesting_depth: 8,
        max_path_length: 128,
    };
    const LIMITS_V2: Limits = Limits {
        max_text_file_bytes: 8 * 1024 * 1024,
        max_list_length: 256,
        max_nesting_depth: 8,
        max_path_length: 128,
    };

    reflect::reflect! {
        #[reflect(version = 1)]
        struct Take {
            name: String,
            start: i64,
            source_in: i64,
            length: i64,
            frames: u64,
            strip: Strip,
        }
    }
    reflect::reflect! {
        #[reflect(version = 1)]
        struct Insert {
            track: String,
            id: String,
            version: String,
            events: Vec<Event>,
            state_bytes: u64,
        }
    }
    reflect::reflect! {
        #[reflect(version = 1)]
        struct Arrangement {
            duration: i64,
            master_gain: f64,
            master_mute: bool,
            takes: Vec<Take>,
            insert: Option<Insert>,
        }
    }
    reflect::reflect! {
        #[reflect(version = 1)]
        struct MidiTrack {
            name: String,
            strip: Strip,
            notes: Vec<Note>,
        }
    }
    reflect::reflect! {
        #[reflect(version = 2)]
        struct Song {
            duration: i64,
            master_gain: f64,
            master_mute: bool,
            takes: Vec<Take>,
            inserts: Vec<Insert>,
            midi: Vec<MidiTrack>,
        }
    }
    reflect::reflect! {
        #[reflect(version = 1)]
        struct Routing {
            buses: Vec<Bus>,
            sends: Vec<TrackSend>,
        }
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<DawArrangement, String> {
        let format = if bytes.starts_with(MAGIC_V1) {
            Format::V1
        } else if bytes.starts_with(MAGIC_V2) {
            Format::V2
        } else {
            return Err("invalid project header or size".into());
        };
        if bytes.len() < 44 {
            return Err("invalid project header or size".into());
        }
        let (payload, digest) = bytes.split_at(bytes.len() - 32);
        if sha256(payload) != digest {
            return Err("project checksum mismatch".into());
        }
        let size = u32::from_le_bytes(payload[8..12].try_into().unwrap()) as usize;
        let (meta, mut rest) = payload[12..]
            .split_at_checked(size)
            .ok_or("missing metadata")?;
        let text = std::str::from_utf8(meta).map_err(|_| "invalid metadata encoding")?;
        let song = match format {
            Format::V1 => {
                let doc =
                    load_text(&Arrangement::desc(), text, &LIMITS_V1).map_err(|e| e.to_string())?;
                let arr = Arrangement::from_value(doc.value).ok_or("invalid arrangement")?;
                Song {
                    duration: arr.duration,
                    master_gain: arr.master_gain,
                    master_mute: arr.master_mute,
                    takes: arr.takes,
                    inserts: arr.insert.into_iter().collect(),
                    midi: Vec::new(),
                }
            }
            Format::V2 => {
                let doc = load_text(&Song::desc(), text, &LIMITS_V2).map_err(|e| e.to_string())?;
                Song::from_value(doc.value).ok_or("invalid song")?
            }
        };

        let mut inserts = Vec::with_capacity(song.inserts.len());
        for fx in song.inserts {
            let len = fx.state_bytes as usize;
            let state_slice = rest.split_off(..len).ok_or("missing insert state")?;
            inserts.push(DawInsertRecord {
                track: fx.track,
                id: fx.id,
                version: fx.version,
                events: fx.events,
                state: Arc::<[u8]>::from(state_slice),
            });
        }

        let mut takes = Vec::with_capacity(song.takes.len());
        for t in song.takes {
            let pcm_bytes = rest
                .split_off(..t.frames as usize * 4)
                .ok_or("truncated take")?;
            let frames: Vec<[i16; 2]> = pcm_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])])
                .collect();
            takes.push(DawTakeRecord {
                name: t.name,
                start: Time(t.start),
                source_in: Time(t.source_in),
                length: Time(t.length),
                strip: t.strip,
                audio: LayeredTakeAudio::new(AudioSampleBuffer::from_frames(frames)),
            });
        }

        let midi_tracks = song
            .midi
            .into_iter()
            .map(|m| DawMidiRecord {
                name: m.name,
                strip: m.strip,
                notes: m.notes,
            })
            .collect();

        let (aux_buses, track_sends) = if rest.is_empty() {
            (Vec::new(), Vec::new())
        } else if format == Format::V2 {
            let body = rest
                .strip_prefix(MAGIC_AUX)
                .ok_or("unexpected audio payload")?;
            let (aux_size, aux_text) = body.split_at_checked(4).ok_or("truncated aux section")?;
            let aux_size = u32::from_le_bytes(aux_size.try_into().unwrap()) as usize;
            if aux_text.len() != aux_size {
                return Err("invalid aux section size".into());
            }
            let aux_str =
                std::str::from_utf8(aux_text).map_err(|_| "invalid aux metadata encoding")?;
            let doc =
                load_text(&Routing::desc(), aux_str, &LIMITS_V2).map_err(|e| e.to_string())?;
            let routing = Routing::from_value(doc.value).ok_or("invalid aux routing")?;
            (routing.buses, routing.sends)
        } else {
            return Err("unexpected audio payload".into());
        };

        Ok(DawArrangement {
            format,
            duration: Time(song.duration),
            master_gain: song.master_gain,
            master_mute: song.master_mute,
            takes,
            midi_tracks,
            inserts,
            aux_buses,
            track_sends,
        })
    }

    pub(super) fn encode(arr: &DawArrangement) -> Result<Vec<u8>, String> {
        let takes: Vec<Take> = arr
            .takes
            .iter()
            .map(|t| Take {
                name: t.name.clone(),
                start: t.start.0,
                source_in: t.source_in.0,
                length: t.length.0,
                frames: t.audio.frame_count() as u64,
                strip: t.strip.clone(),
            })
            .collect();
        let inserts: Vec<Insert> = arr
            .inserts
            .iter()
            .map(|fx| Insert {
                track: fx.track.clone(),
                id: fx.id.clone(),
                version: fx.version.clone(),
                events: fx.events.clone(),
                state_bytes: fx.state.len() as u64,
            })
            .collect();
        let midi: Vec<MidiTrack> = arr
            .midi_tracks
            .iter()
            .map(|m| MidiTrack {
                name: m.name.clone(),
                strip: m.strip.clone(),
                notes: m.notes.clone(),
            })
            .collect();

        let (header, text, aux) = match arr.format {
            Format::V1 => {
                if inserts.len() > 1 || !midi.is_empty() {
                    return Err("a v1 document holds one insert and no MIDI tracks".into());
                }
                if !arr.aux_buses.is_empty() || !arr.track_sends.is_empty() {
                    return Err("aux buses need a v2 project".into());
                }
                let wire = Arrangement {
                    duration: arr.duration.0,
                    master_gain: arr.master_gain,
                    master_mute: arr.master_mute,
                    takes,
                    insert: inserts.into_iter().next(),
                };
                let text = save_text(&Arrangement::desc(), &wire.to_value(), &LIMITS_V1)
                    .map_err(|e| e.to_string())?;
                (MAGIC_V1, text, None)
            }
            Format::V2 => {
                let song = Song {
                    duration: arr.duration.0,
                    master_gain: arr.master_gain,
                    master_mute: arr.master_mute,
                    takes,
                    inserts,
                    midi,
                };
                let text = save_text(&Song::desc(), &song.to_value(), &LIMITS_V2)
                    .map_err(|e| e.to_string())?;
                let aux = if arr.aux_buses.is_empty() && arr.track_sends.is_empty() {
                    None
                } else {
                    let routing = Routing {
                        buses: arr.aux_buses.clone(),
                        sends: arr.track_sends.clone(),
                    };
                    Some(
                        save_text(&Routing::desc(), &routing.to_value(), &LIMITS_V2)
                            .map_err(|e| e.to_string())?,
                    )
                };
                (MAGIC_V2, text, aux)
            }
        };

        let audio_bytes: usize = arr.takes.iter().map(|t| t.audio.frame_count() * 4).sum();
        let state_bytes: usize = arr.inserts.iter().map(|fx| fx.state.len()).sum();
        let aux_bytes = aux.as_ref().map_or(0, |a| 12 + a.len());
        let mut out =
            Vec::with_capacity(12 + text.len() + state_bytes + audio_bytes + aux_bytes + 32);
        out.extend_from_slice(header);
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
        for fx in &arr.inserts {
            out.extend_from_slice(&fx.state);
        }
        for take in &arr.takes {
            take.audio.write_le_bytes(&mut out);
        }
        if let Some(aux) = aux {
            out.extend_from_slice(MAGIC_AUX);
            out.extend_from_slice(&(aux.len() as u32).to_le_bytes());
            out.extend_from_slice(aux.as_bytes());
        }
        out.extend_from_slice(&sha256(&out));
        Ok(out)
    }
}

#[cfg(test)]
mod session_generation {
    use super::*;
    use crate::path_requests::{PathRequestKind, PathRequestOutcome};
    use crate::win32_host::HostEvent;

    #[test]
    fn a_stopped_unplaced_take_survives_all_implicit_project_replacements() {
        let dir = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "session-unplaced-take",
        );
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::Audio);
        app.open_daw_workspace()
            .unwrap()
            .record_audio_take("Original", Time(0), &[[80, -40]; 128])
            .unwrap();
        app.select_studio(StudioId::Dcc);
        let path = app.save_project_as(&dir.join("song.bssession")).unwrap();
        let project = app.capture_project().unwrap();
        let before = app.session_identity.clone();
        assert!(app.unsaved_documents().is_empty());

        // Start at the device boundary with real PCM. An occupied track forces
        // finish_recording to retain the samples for a second placement attempt.
        let frames = (0i16..512).map(|v| [v, -v]).collect::<Vec<_>>();
        let ws = app.daw_workspace_mut().unwrap();
        ws.unplaced_take = Some(CapturedTake {
            start: Time(0),
            frames: frames.clone(),
            dropped_frames: 3,
            device_error: None,
        });
        assert!(
            ws.finish_recording("Original")
                .unwrap_err()
                .contains("already exists")
        );
        assert_eq!(
            ws.recording_state(),
            RecordState::Stopped {
                frames: frames.len()
            }
        );
        // Only placed takes enter the song. Saving it cannot release the capture.
        app.save_project().unwrap();
        assert!(app.unsaved_documents().contains(&"DAW recording"));
        for error in [
            app.apply_session(&project).unwrap_err(),
            app.load_session_from_path(&path).unwrap_err(),
            app.run_script_text(&format!("load_session \"{}\"", path.display()))
                .unwrap_err(),
            app.open_project(&path).unwrap_err(),
            app.new_project().unwrap_err(),
        ] {
            assert!(error.contains("recording"), "{error}");
        }
        app.handle_event(HostEvent::QuickLoadSession).unwrap();
        assert!(app.mode_status.contains("recording"), "{}", app.mode_status);
        app.open_path_request(PathRequestKind::ProjectOpen, path.display().to_string());
        assert!(matches!(app.submit_path_request().unwrap(),
            PathRequestOutcome::NeedsDiscardConfirmation { unsaved, .. } if unsaved.contains("DAW recording")
        ));
        assert!(app.cancel_path_request());
        assert_eq!(before, app.session_identity);
        let ws = app.daw_workspace_mut().unwrap();
        let report = ws.finish_recording("Recovered").unwrap();
        assert_eq!((report.frames, report.dropped_frames), (frames.len(), 3));
        assert_eq!(ws.take_buffer_handle("Recovered").unwrap().frames(), frames);
        assert_eq!(ws.recording_state(), RecordState::Idle);
        assert!(!app.unsaved_documents().contains(&"DAW recording"));
        app.save_project().unwrap();
        app.load_session_from_path(&path).unwrap();
        assert_ne!(before, app.session_identity);
        assert_eq!(
            app.daw_workspace()
                .unwrap()
                .take_buffer_handle("Recovered")
                .unwrap()
                .frames(),
            frames
        );
        // The prompt can still discard a second capture by explicit consent.
        let active = app.session_identity.clone();
        app.daw_workspace_mut().unwrap().unplaced_take = Some(CapturedTake {
            start: Time(0),
            frames: vec![[-77, 188]; 256],
            dropped_frames: 0,
            device_error: None,
        });
        app.open_path_request(PathRequestKind::ProjectOpen, path.display().to_string());
        assert!(matches!(app.submit_path_request().unwrap(),
            PathRequestOutcome::NeedsDiscardConfirmation { unsaved, .. } if unsaved.contains("DAW recording")
        ));
        assert_eq!(active, app.session_identity);
        assert!(matches!(
            app.submit_path_request().unwrap(),
            PathRequestOutcome::Completed { .. }
        ));
        assert_ne!(active, app.session_identity);
        assert_eq!(
            app.daw_workspace().unwrap().recording_state(),
            RecordState::Idle
        );
        assert_eq!(
            app.daw_workspace().unwrap().track_names(),
            ["Original", "Recovered"]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
