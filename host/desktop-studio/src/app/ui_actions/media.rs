//! Audio pattern, DAW and video timeline actions.

use super::*;

impl DesktopStudioApp {
    pub(super) fn ui_audio_daw(&mut self, sub: DawAction) -> Result<(), String> {
        self.daw_action(sub)?;
        if sub == DawAction::Open {
            // The workspace has no file buttons of its own.
            self.mode_status =
                "DAW v2 Workspace ready. Press F9 to import, open, save or export".into();
        }
        Ok(())
    }

    pub(super) fn ui_audio_toggle_play(&mut self) {
        self.workspace.interactive.audio.toggle_play();
        self.mode_status = if self.workspace.interactive.audio.playing {
            "audio playing".to_string()
        } else {
            "audio stopped".to_string()
        };
    }

    pub(super) fn ui_audio_adjust_bpm(&mut self, delta: f32) -> Result<(), String> {
        self.audio_pattern_apply_undoable_edit(AudioPatternEdit::AdjustBpm(delta))?;
        self.mode_status = format!("bpm {:.0}", self.workspace.interactive.audio.bpm);
        Ok(())
    }

    pub(super) fn ui_audio_toggle_mute(&mut self, track: usize) -> Result<(), String> {
        self.audio_pattern_apply_undoable_edit(AudioPatternEdit::ToggleTrackMute { track })?;
        let muted = self
            .workspace
            .interactive
            .audio
            .track_muted
            .get(track)
            .copied()
            .unwrap_or(false);
        self.mode_status = if muted {
            format!("track T{track} muted")
        } else {
            format!("track T{track} active")
        };
        Ok(())
    }

    pub(super) fn ui_audio_select_next_track(&mut self) -> Result<(), String> {
        self.audio_pattern_apply_undoable_edit(AudioPatternEdit::SelectNextTrack)?;
        let t = self.workspace.interactive.audio.selected_track;
        self.mode_status = format!(
            "audio track: {} ({:.0}%)",
            studio_shell::AudioPatternState::track_name(t),
            self.workspace.interactive.audio.track_gain[t] * 100.0
        );
        Ok(())
    }

    pub(super) fn ui_audio_adjust_selected_gain(&mut self, delta: f32) -> Result<(), String> {
        let t = self.workspace.interactive.audio.selected_track;
        self.audio_pattern_apply_undoable_edit(AudioPatternEdit::AdjustTrackGain {
            track: t,
            delta,
        })?;
        self.mode_status = format!(
            "{} gain {:.0}%",
            studio_shell::AudioPatternState::track_name(t),
            self.workspace.interactive.audio.track_gain[t] * 100.0
        );
        Ok(())
    }

    pub(super) fn ui_audio_cycle_master_fx(&mut self) -> Result<(), String> {
        self.audio_pattern_apply_undoable_edit(AudioPatternEdit::CycleMasterFx)?;
        let fx = self.workspace.interactive.audio.master_fx;
        self.mode_status = format!("audio fx: {}", fx.as_str());
        Ok(())
    }

    pub(super) fn ui_audio_toggle_stereo(&mut self) -> Result<(), String> {
        self.audio_pattern_apply_undoable_edit(AudioPatternEdit::ToggleStereoExport)?;
        self.mode_status = if self.workspace.interactive.audio.stereo_export {
            "audio: STEREO".to_string()
        } else {
            "audio: MONO".to_string()
        };
        Ok(())
    }

    pub(super) fn ui_audio_toggle_step(&mut self, track: usize, step: usize) -> Result<(), String> {
        self.workspace.switch_mode(StudioMode::Audio);
        self.audio_pattern_apply_undoable_edit(AudioPatternEdit::ToggleStep { track, step })?;
        self.mode_status = format!("pad T{track}:S{step}");
        Ok(())
    }

    pub(super) fn ui_audio_publish_wav(&mut self) -> Result<(), String> {
        if self.workspace.interactive.audio.stereo_export {
            let dsp = capability_pipeline::execute_real_audio_dsp_wav(
                &mut self.workspace.interactive.audio,
                &mut self.workspace.context.doc.db,
            )?;
            self.workspace.context.selected_uri =
                Some("audio://masters/track_01_master.wav".to_string());
            self.mode_status = format!(
                "audio-dsp wav ({}B, {} nodes)",
                dsp.wav_bytes.len(),
                dsp.graph_eval_order.len()
            );
        } else {
            let uri = apply_studio_action(&mut self.workspace, StudioAction::AudioSynthesizeWav)?;
            self.mode_status = format!(
                "wav {} ({}B)",
                uri, self.workspace.interactive.audio.last_wav_bytes
            );
        }
        Ok(())
    }

    pub(super) fn ui_media_toggle_play(&mut self) {
        self.workspace.interactive.media.toggle_play();
        self.media_source_status(if self.workspace.interactive.media.playing {
            "media playing".to_string()
        } else {
            "media paused".to_string()
        });
    }

    pub(super) fn ui_media_next_clip(&mut self) {
        self.workspace.interactive.media.select_next_clip();
        if let Some(c) = self
            .workspace
            .interactive
            .media
            .clips
            .get(self.workspace.interactive.media.selected_clip_idx)
        {
            self.media_source_status(format!("clip: {}", c.name));
        }
    }

    pub(super) fn ui_media_trim_selected(&mut self, delta: f32) -> Result<(), String> {
        self.adjust_media_clip(|media| media.trim_selected(delta))?;
        if let Some(c) = self
            .workspace
            .interactive
            .media
            .clips
            .get(self.workspace.interactive.media.selected_clip_idx)
        {
            self.media_source_status(format!("trim {} -> {:.1}s", c.name, c.duration_sec));
        }
        Ok(())
    }

    pub(super) fn ui_media_split_clip(&mut self) -> Result<(), String> {
        if self.split_media_clip()? {
            self.media_source_status(format!(
                "split -> {} clips",
                self.workspace.interactive.media.clips.len()
            ));
        } else {
            self.media_source_status("clip too short to split".into());
        }
        Ok(())
    }

    pub(super) fn ui_media_adjust_gain(&mut self, delta: f32) -> Result<(), String> {
        self.adjust_media_clip(|media| media.adjust_gain(delta))?;
        if let Some(c) = self
            .workspace
            .interactive
            .media
            .clips
            .get(self.workspace.interactive.media.selected_clip_idx)
        {
            self.media_source_status(format!("gain {:+.1} dB", c.gain_db));
        }
        Ok(())
    }

    pub(super) fn ui_media_scrub(&mut self, norm: f32) {
        let len = self.workspace.interactive.media.timeline_len_sec;
        self.workspace.interactive.media.scrub_to(norm * len);
        self.sync_timeline_playhead_from_media();
        self.media_source_status(format!(
            "playhead {:.2}s",
            self.workspace.interactive.media.playhead_sec
        ));
    }
}
