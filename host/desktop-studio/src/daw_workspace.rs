//! Live Audio Studio DAW v2 workspace (`GAP2-05`, Node 4.7).
//!
//! Wires `daw::Project::new_v2` (MIDI clip authoring, Linux `.clap`/`.so` plugin
//! discovery + per-track insert chains, `audio-device` capture recording, live
//! `Transport::play` over `DeviceSink`, stem/master WAV bounce, and byte-faithful
//! `.daw` v2 persistence) into Audio Studio UI and script/CLI workflows while
//! leaving legacy `audio_mix.rs` 100% untouched.

mod actions;
mod files;
mod plugins;
mod transport;

pub use files::{BounceExportSummary, WavImportReport};
pub use plugins::DiscoveredClapPlugin;
pub use transport::{LivePlayReport, PlaybackClock, SongState};

pub(crate) use files::{ExportTarget, stem_names};
pub(crate) use plugins::{RenderInserts, render_song};
use transport::SongPlayback;

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use daw::MidiClip;
use daw::project::{Bounce, Bus, Event, Format, Note, Point, Project, Strip, TrackSend};
use daw::transport::Transport;
use foundation::undo::UndoError;
use timeline::time::Time;

use crate::{
    daw_io::{BounceJob, BounceState, CapturedTake, RecordReport, RecordState, Recorder},
    modes_ui::{UiRect, draw_button},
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
    last_playback_clock: PlaybackClock,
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
            last_playback_clock: PlaybackClock::default(),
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
        let bytes = files::daw_wire::encode(&self.arrangement)?;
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
            .and_then(SongPlayback::pending_report);
        if song == SongState::Starting {
            fb.draw_text(32, 422, 1, "Transport: starting song", cyan);
        } else if song == SongState::Playing {
            let clock = self.playback_clock();
            let position = clock.position_label();
            let line = if clock.loop_range.is_some() {
                format!("Playing {position}  loops {}", clock.completed_loops)
            } else {
                format!("Playing {position} / {dur_s:.1} s")
            };
            fb.draw_text(32, 422, 1, &line, cyan);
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
            let clock = self.playback_clock();
            let observed = clock.output.ring_underflows;
            let xruns = observed.map_or_else(|| "unavailable".to_owned(), |n| n.to_string());
            let progress = if clock.position.is_some() {
                clock.position_label()
            } else {
                format!("{} blocks", rep.blocks)
            };
            fb.draw_text(
                32,
                422,
                1,
                &format!("{}  {progress}  ring xruns {xruns}", rep.driver),
                if rep.clean_continuity {
                    mint
                } else if observed.is_some() {
                    gold
                } else {
                    muted
                },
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

#[cfg(test)]
mod session_generation {
    use super::*;
    use crate::path_requests::{PathRequestKind, PathRequestOutcome};
    use crate::win32_host::HostEvent;
    use crate::{DesktopStudioApp, studio_shell::StudioId};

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
