use std::collections::BTreeMap;

use asset_db::AssetKind;
use live_link::{EdlClipSpec, LiveDocument, export_edl_text, studio_bridges::export_edl_frames};

use super::{MediaClip, MediaStudioState};

impl Default for MediaStudioState {
    fn default() -> Self {
        Self {
            clips: vec![
                MediaClip {
                    id: 1,
                    name: "INTRO_SHOT".to_string(),
                    track: 0,
                    start_sec: 0.0,
                    duration_sec: 4.5,
                    gain_db: 0.0,
                },
                MediaClip {
                    id: 2,
                    name: "TERRAIN_FLY".to_string(),
                    track: 0,
                    start_sec: 4.5,
                    duration_sec: 6.5,
                    gain_db: 0.0,
                },
                MediaClip {
                    id: 3,
                    name: "AMBIENT_BED".to_string(),
                    track: 1,
                    start_sec: 0.0,
                    duration_sec: 11.0,
                    gain_db: -4.0,
                },
                MediaClip {
                    id: 4,
                    name: "SFX_STING".to_string(),
                    track: 1,
                    start_sec: 11.0,
                    duration_sec: 3.0,
                    gain_db: -1.5,
                },
            ],
            selected_clip_idx: 0,
            playhead_sec: 2.0,
            playing: false,
            timeline_len_sec: 16.0,
            last_edl_bytes: 0,
            last_mp4_bytes: 0,
            next_clip_id: 5,
        }
    }
}

impl MediaStudioState {
    pub(crate) fn swap_edit_list(&mut self, other: &mut Self) {
        std::mem::swap(&mut self.clips, &mut other.clips);
        std::mem::swap(&mut self.selected_clip_idx, &mut other.selected_clip_idx);
        std::mem::swap(&mut self.next_clip_id, &mut other.next_clip_id);
    }

    pub fn toggle_play(&mut self) {
        self.playing = !self.playing;
    }

    pub fn advance(&mut self, dt_secs: f32) {
        if !self.playing || !dt_secs.is_finite() || dt_secs <= 0.0 {
            return;
        }
        self.playhead_sec = (self.playhead_sec + dt_secs) % self.timeline_len_sec.max(1.0);
    }

    pub fn scrub_to(&mut self, sec: f32) {
        if sec.is_finite() {
            self.playhead_sec = sec.clamp(0.0, self.timeline_len_sec);
        }
    }

    pub fn select_next_clip(&mut self) {
        if !self.clips.is_empty() {
            self.selected_clip_idx = (self.selected_clip_idx + 1) % self.clips.len();
        }
    }

    pub fn trim_selected(&mut self, delta_sec: f32) {
        if let Some(c) = self.clips.get_mut(self.selected_clip_idx)
            && delta_sec.is_finite()
        {
            c.duration_sec = (c.duration_sec + delta_sec).clamp(0.5, 12.0);
        }
    }

    pub fn adjust_gain(&mut self, delta_db: f32) {
        if let Some(c) = self.clips.get_mut(self.selected_clip_idx)
            && delta_db.is_finite()
        {
            c.gain_db = (c.gain_db + delta_db).clamp(-24.0, 12.0);
        }
    }

    /// Ensures `next_clip_id` is strictly greater than `max_existing_id`
    /// (saturating at `u32::MAX`) so subsequent splits do not collide with
    /// restored clip IDs.
    pub fn ensure_next_clip_id_above(&mut self, max_existing_id: u32) {
        self.next_clip_id = self.next_clip_id.max(max_existing_id.saturating_add(1));
    }

    pub fn split_selected_at_playhead(&mut self) -> bool {
        if self.clips.len() >= 16 || self.selected_clip_idx >= self.clips.len() {
            return false;
        }
        let orig = self.clips[self.selected_clip_idx].clone();
        if orig.duration_sec < 1.0 {
            return false;
        }
        let id = self.next_clip_id;
        if self.clips.iter().any(|c| c.id == id) {
            return false;
        }
        let split_at = if self.playhead_sec > orig.start_sec + 0.25
            && self.playhead_sec < orig.start_sec + orig.duration_sec - 0.25
        {
            self.playhead_sec
        } else {
            orig.start_sec + orig.duration_sec * 0.5
        };
        let d1 = (split_at - orig.start_sec).max(0.25);
        let d2 = (orig.duration_sec - d1).max(0.25);
        self.clips[self.selected_clip_idx].duration_sec = d1;
        self.next_clip_id = self.next_clip_id.saturating_add(1);
        let right = MediaClip {
            id,
            name: format!("{}_B", orig.name),
            track: orig.track,
            start_sec: split_at,
            duration_sec: d2,
            gain_db: orig.gain_db,
        };
        self.clips.insert(self.selected_clip_idx + 1, right);
        true
    }

    pub fn export_edl_and_publish(
        &mut self,
        doc: &mut LiveDocument,
    ) -> Result<(String, String), String> {
        let edl = self.encode_edl()?;
        let uri = self.publish_edl(doc, &edl);
        Ok((uri, edl))
    }

    fn edl_clips(&self) -> impl Iterator<Item = EdlClipSpec<'_>> {
        self.clips.iter().map(|c| EdlClipSpec {
            name: &c.name,
            track: if c.track == 0 { "V" } else { "A" },
            start_sec: c.start_sec,
            duration_sec: c.duration_sec,
            gain_db: c.gain_db,
        })
    }

    pub(crate) fn encode_edl(&self) -> Result<String, String> {
        export_edl_text(
            "BROADSWORD_MEDIA_TIMELINE",
            &self.edl_clips().collect::<Vec<_>>(),
        )
    }

    /// File and scratch interchange use the workspace clock. Export remains
    /// available offline because the source positions live in the document.
    pub(crate) fn encode_bound_edl(
        &self,
        fps: u32,
        bound: &BTreeMap<u32, crate::media_import::Footage>,
    ) -> Result<String, String> {
        if bound.is_empty() {
            return self.encode_edl();
        }
        let events = self
            .edl_clips()
            .zip(&self.clips)
            .map(|(spec, clip)| {
                spec.at_rate(
                    fps,
                    bound.get(&clip.id).map_or(0., |file| file.source_in_sec),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        export_edl_frames("BROADSWORD_MEDIA_TIMELINE", &events)
    }

    pub(crate) fn publish_edl(&mut self, doc: &mut LiveDocument, edl: &str) -> String {
        self.last_edl_bytes = edl.len();

        let uri = "media://timelines/master.edl".to_string();
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "cmx3600_edl".into());
        meta.insert("clips".into(), self.clips.len().to_string());
        doc.db
            .upsert(&uri, AssetKind::Generic, edl.as_bytes().to_vec(), meta);
        uri
    }
}
