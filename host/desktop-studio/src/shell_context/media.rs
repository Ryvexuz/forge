use crate::{
    DesktopStudioApp,
    media_import::{Footage, MAX_SOURCE_IN_SEC, State},
    media_workspace::LiveMedia,
    studio_shell::MediaStudioState,
};
use std::collections::BTreeMap;
use timeline::{
    edit::Edit,
    time::{TICKS_PER_SECOND, Time},
};

// A cut can change both timelines. A bind changes only the source, and a
// driver-only operation must leave the active edit list and preview alone.
// Keep paths and offsets, never decoded frames, access grants or export jobs.
#[derive(Default)]
pub(crate) struct MediaHistory {
    undo: Vec<MediaChange>,
    redo: Vec<MediaChange>,
}

struct MediaChange {
    driver: bool,
    clips: Option<MediaStudioState>,
    bindings: Option<BTreeMap<u32, Footage>>,
}

impl DesktopStudioApp {
    pub(crate) fn record_media_edit(
        &mut self,
        driver: Option<Edit>,
        next: Option<MediaStudioState>,
    ) -> Result<(), String> {
        let bindings = next.as_ref().map(|_| {
            self.media_import
                .bindings(&self.workspace.interactive.media.clips)
        });
        self.commit_media_edit(driver, next, bindings, false)
    }

    pub(crate) fn record_media_binding(&mut self, next: State, open: bool) -> Result<(), String> {
        let clips = &self.workspace.interactive.media.clips;
        let bound = next.bindings(clips);
        if bound == self.media_import.bindings(clips) {
            // Relinking the same path can still replace a missing source.
            let preview =
                self.prepare_media_preview(&self.workspace.interactive.media, &bound, open)?;
            self.install_media_preview(preview);
            return Ok(());
        }
        self.commit_media_edit(None, None, Some(bound), open)
    }

    fn commit_media_edit(
        &mut self,
        driver: Option<Edit>,
        clips: Option<MediaStudioState>,
        bindings: Option<BTreeMap<u32, Footage>>,
        open: bool,
    ) -> Result<(), String> {
        let mut change = MediaChange {
            driver: driver.is_some(),
            clips,
            bindings,
        };
        let preview = self.prepare_change(&change, open)?;
        if let Some(edit) = driver {
            self.timeline_undo
                .apply(&mut self.timeline_view.timeline, edit)
                .map_err(|e| format!("timeline edit failed: {e:?}"))?;
        }
        self.swap_media_change(&mut change, preview);
        self.media_history.redo.clear();
        self.media_history.undo.push(change);
        self.evaluate_live_timeline();
        Ok(())
    }

    fn prepare_change(
        &self,
        change: &MediaChange,
        open: bool,
    ) -> Result<Option<Box<LiveMedia>>, String> {
        let Some(bound) = &change.bindings else {
            return Ok(None);
        };
        let media = change
            .clips
            .as_ref()
            .unwrap_or(&self.workspace.interactive.media);
        self.prepare_media_preview(media, bound, open)
    }

    // All fallible work, including the driver operation, precedes this swap.
    fn swap_media_change(&mut self, change: &mut MediaChange, preview: Option<Box<LiveMedia>>) {
        let Some(bound) = &mut change.bindings else {
            return;
        };
        let sources = self.daw_io.sources.clone();
        let mut inputs = sources.current();
        let current = &mut self.workspace.interactive.media;
        let previous = self.media_import.bindings(&current.clips);
        if let Some(clips) = &mut change.clips {
            clips.swap_edit_list(current);
        }
        self.media_import = State::restored(
            &current.clips,
            std::mem::replace(bound, previous),
            self.media_import.access.clone(),
        );
        *inputs = self.export_sources();
        self.install_media_preview(preview);
    }

    pub(crate) fn move_media_history(&mut self, redo: bool) -> Result<bool, String> {
        let history = &self.media_history;
        let Some(change) = (if redo { &history.redo } else { &history.undo }).last() else {
            return Ok(false);
        };
        let preview = self.prepare_change(change, false)?;
        if change.driver {
            let driver = &mut self.timeline_view.timeline;
            let changed = if redo {
                self.timeline_undo.redo(driver)
            } else {
                self.timeline_undo.undo(driver)
            }
            .map_err(|e| format!("timeline history failed: {e:?}"))?;
            if !changed {
                return Err("timeline history is out of sync".into());
            }
        }
        let mut change = if redo {
            self.media_history.redo.pop()
        } else {
            self.media_history.undo.pop()
        }
        .expect("history entry");
        self.swap_media_change(&mut change, preview);
        if redo {
            self.media_history.undo.push(change);
        } else {
            self.media_history.redo.push(change);
        }
        self.evaluate_live_timeline();
        Ok(true)
    }

    pub(crate) fn split_media_clip(&mut self) -> Result<bool, String> {
        let mut next = self.workspace.interactive.media.clone();
        if !next.split_selected_at_playhead() {
            return Ok(false);
        }
        // The EDL can snap to the selected clip's midpoint. Use that actual
        // cut (and its audio/video track), even when the cursor lies elsewhere.
        let right = &next.clips[next.selected_clip_idx + 1];
        let at = Time((right.start_sec as f64 * TICKS_PER_SECOND as f64).round() as i64);
        let track = if right.track == 0 { 2 } else { 1 };
        let driver = self
            .timeline_view
            .timeline
            .tracks
            .get(track)
            .ok_or("missing media driver")?;
        let edit = driver
            .clips
            .iter()
            .position(|c| at.0 > c.start.0 && at.0 < c.start.0 + c.len.0)
            .map(|clip| Edit::SplitClip { track, clip, at });
        // The selected left half is authoritative even when another clip
        // with the same name starts closer to this cut.
        let left = &next.clips[next.selected_clip_idx];
        let mut bound = self
            .media_import
            .bindings(&self.workspace.interactive.media.clips);
        if let Some(mut footage) = bound.get(&left.id).cloned() {
            footage.source_in_sec += f64::from(right.start_sec) - f64::from(left.start_sec);
            if !(0.0..=MAX_SOURCE_IN_SEC).contains(&footage.source_in_sec) {
                return Err("split exceeds media source offset range".into());
            }
            bound.insert(right.id, footage);
        }
        self.commit_media_edit(edit, Some(next), Some(bound), false)?;
        Ok(true)
    }

    pub(crate) fn adjust_media_clip(
        &mut self,
        update: impl FnOnce(&mut MediaStudioState),
    ) -> Result<(), String> {
        let mut next = self.workspace.interactive.media.clone();
        update(&mut next);
        if next.clips != self.workspace.interactive.media.clips {
            self.record_media_edit(None, Some(next))?;
        }
        Ok(())
    }
}

impl MediaHistory {
    pub(crate) fn depth(&self) -> usize {
        self.undo.len()
    }
}
