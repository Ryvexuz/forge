use crate::{DesktopStudioApp, studio_shell::MediaStudioState};
use timeline::{
    edit::Edit,
    time::{TICKS_PER_SECOND, Time},
};

// An EDL edit and a driver edit may occur together (split), or independently
// (gain, trim, direct timeline edit). Track their order in a single history.
// Only clip contents and selection swap. Leave transport and exports intact.
#[derive(Default)]
pub(crate) struct MediaHistory {
    undo: Vec<MediaChange>,
    redo: Vec<MediaChange>,
}

struct MediaChange {
    driver: bool,
    clips: Option<MediaStudioState>,
}

impl DesktopStudioApp {
    pub(crate) fn record_media_edit(
        &mut self,
        driver: Option<Edit>,
        mut next: Option<MediaStudioState>,
    ) -> Result<(), String> {
        let changes_driver = driver.is_some();
        if let Some(edit) = driver {
            self.timeline_undo
                .apply(&mut self.timeline_view.timeline, edit)
                .map_err(|e| format!("timeline edit failed: {e:?}"))?;
        }
        if let Some(media) = next.as_mut() {
            media.swap_edit_list(&mut self.workspace.interactive.media);
        }
        self.media_history.redo.clear();
        self.media_history.undo.push(MediaChange {
            driver: changes_driver,
            clips: next,
        });
        self.evaluate_live_timeline();
        Ok(())
    }

    pub(crate) fn move_media_history(&mut self, redo: bool) -> Result<bool, String> {
        let MediaHistory { undo, redo: future } = &mut self.media_history;
        let (from, to) = if redo { (future, undo) } else { (undo, future) };
        let Some(change) = from.last_mut() else {
            return Ok(false);
        };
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
        if let Some(clips) = change.clips.as_mut() {
            clips.swap_edit_list(&mut self.workspace.interactive.media);
        }
        to.push(from.pop().expect("history entry"));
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
        self.record_media_edit(edit, Some(next))?;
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
