//! Audio Studio actions and legacy DAW commands.

use std::path::Path;

use daw::MidiClip;
use timeline::time::Time;

use super::{
    DAW_SAMPLE_RATE, DEFAULT_BLOCK_FRAMES, DawAction, DawUiSummary, DawWorkspace, GAIN_STEP_DB,
    SongState, gain_label,
};
use crate::{
    DesktopStudioApp,
    daw_io::{BounceState, RecordState, ResampledImportReport},
    studio_shell::{StudioId, StudioMode},
};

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
    pub(crate) fn require_audio_for_daw(&self) -> Result<(), String> {
        if self.active_studio != StudioId::Audio
            || self.workspace.active_mode != StudioMode::Audio
            || self.playtest.is_some()
        {
            return Err("Switch to Audio Studio first".into());
        }
        Ok(())
    }

    pub(crate) fn showing_daw_workspace(&self) -> bool {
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

    pub(crate) fn sync_daw_ui_summary(&mut self) {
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

    fn new_daw_workspace(&self) -> Result<Box<DawWorkspace>, String> {
        let mut ws = DawWorkspace::new(8.0)?;
        let _ = ws.set_undo_capacity(self.document_undo.daw_capacity());
        let _ = ws.set_undo_memory_budget_bytes(self.document_undo.daw_memory_budget_bytes());
        Ok(Box::new(ws))
    }

    fn check_daw_open(&self) -> Result<(), String> {
        if self.playtest.is_some() {
            return Err("Switch to Audio Studio first".into());
        }
        if self.mix.is_some() {
            return Err("Close Offline Mix before opening DAW v2 Workspace".into());
        }
        Ok(())
    }

    /// A take waiting for placement isn't part of either saved document.
    /// An edit saved in the song file or the project can safely be replaced.
    pub(crate) fn check_daw_song_change(&self) -> Result<(), String> {
        if self.has_pending_recording() {
            return Err("Finish the recording before closing or replacing the song".into());
        }
        if self.daw_workspace().is_some_and(DawWorkspace::dirty)
            && self.dirty_documents().contains(&crate::StudioDoc::Daw)
        {
            return Err("Save the song or project before closing or replacing the song".into());
        }
        Ok(())
    }

    /// The script can request a song from another studio. Keep the view and
    /// any existing workspace intact until decoding has succeeded.
    pub(crate) fn load_daw_song(&mut self, path: &Path) -> Result<daw::project::Format, String> {
        self.check_daw_open()?;
        self.check_daw_song_change()?;
        let format = if let Some(ws) = &mut self.daw_ws {
            ws.load_daw_file(path)?
        } else {
            let mut ws = self.new_daw_workspace()?;
            let format = ws.load_daw_file(path)?;
            self.daw_ws = Some(ws);
            format
        };
        self.sync_daw_ui_summary();
        Ok(format)
    }

    /// Opens (or returns) the Audio Studio Live DAW v2 workspace.
    pub fn open_daw_workspace(&mut self) -> Result<&mut DawWorkspace, String> {
        self.require_audio_for_daw()?;
        self.check_daw_open()?;
        if self.daw_ws.is_none() {
            self.daw_ws = Some(self.new_daw_workspace()?);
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

    /// Unconditionally drops the workspace in Audio Studio. User actions
    /// check for unsaved edits and pending takes before calling this.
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

    pub(crate) fn daw_action(&mut self, action: DawAction) -> Result<(), String> {
        self.require_audio_for_daw()?;
        match action {
            DawAction::Open => {
                let _ = self.open_daw_workspace()?;
                return Ok(());
            }
            DawAction::Close => {
                self.check_daw_song_change()?;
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
                    // Capture opens asynchronously. The live recording state
                    // reports whether the device opened and frames arrived.
                    "Requested recording from the default input".into()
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
                    "Offline play: {} blocks, {} frames, device xruns unavailable",
                    rep.blocks, rep.frames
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

    pub(crate) fn daw_command(&mut self, line: &str) -> Result<String, String> {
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
                self.daw_action(DawAction::Close)?;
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
                let fmt = self.load_daw_song(Path::new(path))?;
                self.select_studio(StudioId::Audio);
                self.mode_status = format!("Loaded song {path}");
                Ok(format!("loaded {fmt:?}"))
            }
            _ => Err(format!("unknown DAW command: {line}")),
        }
    }
}
