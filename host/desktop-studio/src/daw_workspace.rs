//! Live Audio Studio DAW v2 workspace (`GAP2-05`, Node 4.7).
//!
//! Wires `daw::Project::new_v2` (MIDI clip authoring, Linux `.clap`/`.so` plugin
//! discovery + per-track insert chains, `audio-device` capture recording, live
//! `Transport::play` over `DeviceSink`, stem/master WAV bounce, and byte-faithful
//! `.daw` v2 persistence) into Audio Studio UI and script/CLI workflows while
//! leaving legacy `audio_mix.rs` 100% untouched.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use asset_db::{AssetDb, AssetKind};
use audio_device::backend::{Inventory, enumerate_devices};
use audio_dsp::plugin::{
    ClapPluginInstance, ParamInfo, PluginIdentity, discover_clap_plugins, discover_clap_plugins_in,
};
use audio_dsp::sink::NullSink;
use daw::MidiClip;
use daw::project::{Bounce, Event, Format, Note, Project, Strip};
use daw::transport::Transport;
use timeline::time::Time;

use crate::{
    DesktopStudioApp,
    modes_ui::{UiRect, draw_button},
    studio_shell::{StudioId, StudioMode},
    viewport::{StudioFramebuffer, rgb},
};

/// Fixed DAW project sample rate (48 kHz stereo PCM16, matching `daw::project`).
pub const DAW_SAMPLE_RATE: u32 = 48_000;
/// Default streaming block size in stereo frames for live/offline transport.
pub const DEFAULT_BLOCK_FRAMES: usize = 512;
/// Maximum `.daw` v2 file size accepted from disk (matching `daw::project::storage`).
const MAX_DAW_V2_BYTES: u64 = 160 * 1024 * 1024;
#[cfg(target_os = "linux")]
const MAX_DISCOVERY_DEPTH: usize = 8;

static SAFE_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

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
    ] {
        if rect.contains(x, y) {
            return Some(action);
        }
    }
    None
}

/// Interactive Audio Studio Live DAW v2 Workspace backed by `daw::Project` (`Format::V2`).
pub struct DawWorkspace {
    project: Project,
    catalog: BTreeMap<String, DiscoveredClapPlugin>,
    duplicate_plugin_ids: Vec<(String, PathBuf)>,
    last_bounce: Option<Bounce>,
    transport: Option<Transport>,
    transport_block_frames: usize,
    last_live_report: Option<LivePlayReport>,
    selected_track: usize,
    master_gain: f64,
    master_mute: bool,
    bpm: f64,
    dirty: bool,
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
            project,
            catalog: BTreeMap::new(),
            duplicate_plugin_ids: Vec::new(),
            last_bounce: None,
            transport: None,
            transport_block_frames: DEFAULT_BLOCK_FRAMES,
            last_live_report: None,
            selected_track: 0,
            master_gain: 1.0,
            master_mute: false,
            bpm: 120.0,
            dirty: false,
            path: None,
        })
    }

    #[must_use]
    pub fn project(&self) -> &Project {
        &self.project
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
        self.dirty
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
        self.last_bounce.as_ref()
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

    fn invalidate_render(&mut self) {
        self.last_bounce = None;
        self.transport = None;
        self.dirty = true;
    }

    pub fn set_duration(&mut self, duration: Time) -> Result<(), String> {
        self.project.set_duration(duration)?;
        self.invalidate_render();
        Ok(())
    }

    pub fn set_master(&mut self, gain: f64, mute: bool) -> Result<(), String> {
        self.project.set_master(gain, mute)?;
        self.master_gain = gain;
        self.master_mute = mute;
        self.invalidate_render();
        Ok(())
    }

    pub fn set_strip(&mut self, name: &str, strip: Strip) -> Result<(), String> {
        self.project.set_strip(name, strip)?;
        self.invalidate_render();
        Ok(())
    }

    /// Records stereo 48 kHz PCM16 frames as an audio take on the v2 project.
    pub fn record_audio_take(
        &mut self,
        name: &str,
        start: Time,
        frames: &[[i16; 2]],
    ) -> Result<(), String> {
        self.project.record(name, start, frames)?;
        self.invalidate_render();
        Ok(())
    }

    /// Imports a 48 kHz stereo PCM16 WAV as an audio take.
    pub fn import_wav_take(&mut self, name: &str, start: Time, wav: &[u8]) -> Result<(), String> {
        self.project.import(name, start, wav)?;
        self.invalidate_render();
        Ok(())
    }

    /// Places and trims an existing audio take on the timeline.
    pub fn place_take(
        &mut self,
        name: &str,
        start: Time,
        source_in: Time,
        length: Time,
    ) -> Result<(), String> {
        self.project.place(name, start, source_in, length)?;
        self.invalidate_render();
        Ok(())
    }

    /// Punches stereo PCM16 frames into an existing audio take.
    pub fn punch_take(&mut self, name: &str, at: Time, frames: &[[i16; 2]]) -> Result<(), String> {
        self.project.punch(name, at, frames)?;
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
        self.project.add_midi(track_name, notes)?;
        self.invalidate_render();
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
        self.project.set_notes(track_name, notes)?;
        self.invalidate_render();
        Ok(count)
    }

    /// Adds a MIDI track with sample-exact [`daw::project::Note`] events.
    pub fn add_midi_notes(&mut self, track_name: &str, notes: Vec<Note>) -> Result<(), String> {
        self.project.add_midi(track_name, notes)?;
        self.invalidate_render();
        Ok(())
    }

    /// Replaces a MIDI track's sample-exact [`daw::project::Note`] events.
    pub fn set_midi_notes(&mut self, track_name: &str, notes: Vec<Note>) -> Result<(), String> {
        self.project.set_notes(track_name, notes)?;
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
        let mut candidates = discover_clap_plugins_in(search_dirs);
        #[cfg(target_os = "linux")]
        {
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
        }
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
        self.project.push_insert(track_name, instance, events)?;
        self.invalidate_render();
        Ok(())
    }

    /// Detaches all CLAP inserts from the project.
    pub fn detach_inserts(&mut self) {
        self.project.detach();
        self.invalidate_render();
    }

    /// Instantiates fresh CLAP instances in `Project::inserts()` order and bounces
    /// all stems + master WAV.
    pub fn bounce(&mut self) -> Result<&Bounce, String> {
        let mut instances = Vec::new();
        for (_track, plugin_id) in self.project.inserts() {
            let entry = self.catalog.get(plugin_id).ok_or_else(|| {
                format!(
                    "missing discovered CLAP plugin '{plugin_id}' required to bounce this project"
                )
            })?;
            let inst = ClapPluginInstance::load(&entry.path).map_err(|e| e.to_string())?;
            instances.push(inst);
        }
        let bounce = self.project.bounce_chain(instances)?;
        let transport = Transport::from_bounce(&bounce, self.transport_block_frames)?;
        self.last_bounce = Some(bounce);
        self.transport = Some(transport);
        Ok(self.last_bounce.as_ref().expect("bounce stored"))
    }

    /// Publishes the latest bounced master WAV (bouncing first if needed) into `AssetDb`.
    pub fn publish_master_to_asset_db(&mut self, db: &mut AssetDb) -> Result<String, String> {
        let master = self.bounce()?.master.clone();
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
        if self.last_bounce.is_none() {
            let _ = self.bounce()?;
        }
        let bounce = self.last_bounce.as_ref().ok_or("missing bounced audio")?;
        let master_path = dir.join("master.wav");
        write_bytes_atomic_safe(&master_path, &bounce.master, "master WAV")?;

        let mut stem_paths = Vec::with_capacity(bounce.stems.len());
        let mut used_names = HashSet::new();
        for (idx, (track_name, wav)) in bounce.stems.iter().enumerate() {
            let safe = sanitize_stem_filename(track_name, idx);
            let filename = if used_names.insert(safe.clone()) {
                format!("stem-{safe}.wav")
            } else {
                format!("stem-{safe}-{idx}.wav")
            };
            let stem_path = dir.join(filename);
            write_bytes_atomic_safe(&stem_path, wav, "stem WAV")?;
            stem_paths.push((track_name.clone(), stem_path));
        }

        let daw_path = if include_daw_file {
            let p = dir.join("song.daw");
            let bytes = self.project.save()?;
            write_bytes_atomic_safe(&p, &bytes, "DAW v2 project")?;
            Some(p)
        } else {
            None
        };

        Ok(BounceExportSummary {
            dir: dir.to_path_buf(),
            master_path,
            stem_paths,
            daw_path,
            master_bytes: bounce.master.len(),
        })
    }

    /// Enumerates host audio devices via `audio_device::backend::enumerate_devices`.
    pub fn enumerate_audio_devices() -> Result<Inventory, String> {
        enumerate_devices()
    }

    fn ensure_transport(&mut self, block_frames: usize) -> Result<&mut Transport, String> {
        if block_frames == 0 {
            return Err("block_frames must be > 0".into());
        }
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

    /// Moves the transport playhead to `at`.
    pub fn seek(&mut self, at: Time) -> Result<(), String> {
        let block = self.transport_block_frames;
        let transport = self.ensure_transport(block)?;
        transport.seek(at)
    }

    /// Current playhead position (zero before first bounce/seek).
    #[must_use]
    pub fn playhead_position(&self) -> Time {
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
        use audio_device::backend::Capture;
        use audio_dsp::sink::DeviceSink;

        let transport = self.ensure_transport(block_frames)?;
        transport.seek(at)?;
        let mut sink = DeviceSink::open_default(DAW_SAMPLE_RATE, 2, block_frames)
            .map_err(|e| e.to_string())?;
        let mut cfg = audio_device::config::default_profile().map_err(|e| e.to_string())?;
        cfg.sample_rate = DAW_SAMPLE_RATE;
        cfg.channels = 2;
        let mut capture = Capture::open(&cfg)?;
        let (report, pcm) = transport.record(&mut sink, &mut capture, frames, timeout)?;
        let cap_ev = capture.finish()?;
        let play_ev = sink.finish().map_err(|e| e.to_string())?;
        self.project.record(take_name, at, &pcm)?;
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
        let fmt = project.format();
        self.project = project;
        self.last_bounce = None;
        self.transport = None;
        self.selected_track = 0;
        self.dirty = false;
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
        self.dirty = false;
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
        draw_button(fb, BTN_PLAY_LIVE, "PLAY LIVE", cyan, true);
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

        if let Some(ref rep) = self.last_live_report {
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
        if let Some(ref b) = self.last_bounce {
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
        }
        fb.draw_text(
            32,
            468,
            1,
            if self.dirty {
                "Unsaved v2 edits"
            } else {
                "v2 synced"
            },
            if self.dirty { gold } else { mint },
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
                        "[{kind_tag}] Pan {:+.2}  Inserts: {}",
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
    let mut file =
        fs::File::create_new(&tmp).map_err(|e| format!("stage {label} {}: {e}", tmp.display()))?;
    let res = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(e) = res.and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write {label} {}: {e}", path.display()));
    }
    Ok(())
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

    pub(super) fn sync_daw_ui_summary(&mut self) {
        self.workspace.interactive.daw_ui = match &self.daw_ws {
            Some(ws) => ws.ui_summary(),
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
            self.daw_ws = Some(Box::new(DawWorkspace::new(8.0)?));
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
        self.daw_ws = None;
        self.sync_daw_ui_summary();
        self.mode_status = "Returned to Audio pattern".into();
        Ok(())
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
                let (master_len, stem_count) = {
                    let b = ws.bounce()?;
                    (b.master.len(), b.stems.len())
                };
                let uri = ws.publish_master_to_asset_db(&mut self.workspace.context.doc.db)?;
                self.workspace.context.selected_uri = Some(uri);
                format!("Bounced v2 master ({master_len} B, {stem_count} stems)")
            }
            DawAction::PlayOffline => {
                let rep = ws.play_offline(DAW_SAMPLE_RATE as usize, DEFAULT_BLOCK_FRAMES)?;
                format!(
                    "Offline play: {} blocks, {} frames, {} xruns",
                    rep.blocks, rep.frames, rep.xruns
                )
            }
            DawAction::PlayLive => {
                let rep = ws.play_live_device(DAW_SAMPLE_RATE as usize, DEFAULT_BLOCK_FRAMES)?;
                format!(
                    "Live play ({}): {} blocks, {} frames, {} xruns",
                    rep.driver, rep.blocks, rep.frames, rep.xruns
                )
            }
        };
        self.sync_daw_ui_summary();
        self.mode_status = status;
        Ok(())
    }

    pub(super) fn daw_command(&mut self, line: &str) -> Result<String, String> {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        match tokens.as_slice() {
            ["query", "daw"] => {
                let summary = &self.workspace.interactive.daw_ui;
                Ok(format!(
                    "active={} tracks={} midi={} inserts={} plugins={} master_bytes={}",
                    summary.active,
                    summary.track_count,
                    summary.midi_track_count,
                    summary.insert_count,
                    summary.discovered_plugins,
                    summary.last_master_bytes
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
            ["daw_bounce"] => {
                self.daw_action(DawAction::Bounce)?;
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
            ["daw_save", path] => {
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
