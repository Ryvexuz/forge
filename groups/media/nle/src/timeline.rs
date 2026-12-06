//! Integer-tick multitrack timeline, proxy mapping, ripple trim, roll edit, razor split, and undo.

use std::collections::BTreeMap;
use std::fmt;

pub type TrackId = u64;
pub type ClipId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionTier {
    Full4K,
    Proxy720p,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaClip {
    pub id: ClipId,
    pub track_id: TrackId,
    pub asset_id: u32,
    pub start_tick: u64,
    pub duration_ticks: u64,
    pub source_in_tick: u64,
    pub source_total_ticks: u64,
}

impl MediaClip {
    #[must_use]
    pub const fn end_tick(&self) -> u64 {
        self.start_tick + self.duration_ticks
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSample {
    pub clip_id: ClipId,
    pub asset_id: u32,
    pub source_tick: u64,
    pub source_frame: u64,
    pub width: usize,
    pub height: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    TrackLimitExceeded,
    ClipLimitExceeded,
    MissingTrack(TrackId),
    MissingClip(ClipId),
    OverlapDetected,
    InvalidRange(&'static str),
    NothingToUndo,
    NothingToRedo,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TrackLimitExceeded => write!(f, "track limit exceeded"),
            Self::ClipLimitExceeded => write!(f, "clip limit exceeded"),
            Self::MissingTrack(id) => write!(f, "missing track {id}"),
            Self::MissingClip(id) => write!(f, "missing clip {id}"),
            Self::OverlapDetected => write!(f, "clip overlaps existing clip on track"),
            Self::InvalidRange(m) => write!(f, "invalid clip edit range: {m}"),
            Self::NothingToUndo => write!(f, "undo stack empty"),
            Self::NothingToRedo => write!(f, "redo stack empty"),
        }
    }
}

impl std::error::Error for EditError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineState {
    pub ticks_per_sec: u64,
    pub fps: u64,
    pub max_tracks: usize,
    pub max_clips: usize,
    next_id: u64,
    pub tracks: BTreeMap<TrackId, String>,
    pub clips: BTreeMap<ClipId, MediaClip>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NleTimeline {
    state: TimelineState,
    undo_stack: Vec<TimelineState>,
    redo_stack: Vec<TimelineState>,
}

impl NleTimeline {
    #[must_use]
    pub fn new(ticks_per_sec: u64, fps: u64, max_tracks: usize, max_clips: usize) -> Self {
        Self {
            state: TimelineState {
                ticks_per_sec,
                fps,
                max_tracks,
                max_clips,
                next_id: 1,
                tracks: BTreeMap::new(),
                clips: BTreeMap::new(),
            },
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    #[must_use]
    pub fn state(&self) -> &TimelineState {
        &self.state
    }

    #[must_use]
    pub fn total_duration_ticks(&self) -> u64 {
        self.state.clips.values().map(MediaClip::end_tick).max().unwrap_or(0)
    }

    pub fn add_track(&mut self, name: &str) -> Result<TrackId, EditError> {
        if self.state.tracks.len() >= self.state.max_tracks {
            return Err(EditError::TrackLimitExceeded);
        }
        let snap = self.state.clone();
        let id = self.state.next_id;
        self.state.next_id += 1;
        self.state.tracks.insert(id, name.to_string());
        self.undo_stack.push(snap);
        self.redo_stack.clear();
        Ok(id)
    }

    pub fn add_clip(
        &mut self,
        track_id: TrackId,
        asset_id: u32,
        start_tick: u64,
        duration_ticks: u64,
        source_in_tick: u64,
        source_total_ticks: u64,
    ) -> Result<ClipId, EditError> {
        if !self.state.tracks.contains_key(&track_id) {
            return Err(EditError::MissingTrack(track_id));
        }
        if self.state.clips.len() >= self.state.max_clips {
            return Err(EditError::ClipLimitExceeded);
        }
        let Some(src_end) = source_in_tick.checked_add(duration_ticks) else {
            return Err(EditError::InvalidRange("overflow"));
        };
        if duration_ticks == 0 || src_end > source_total_ticks || start_tick.checked_add(duration_ticks).is_none() {
            return Err(EditError::InvalidRange("invalid duration or source window"));
        }
        let candidate_end = start_tick + duration_ticks;
        if self.state.clips.values().any(|c| {
            c.track_id == track_id && start_tick < c.end_tick() && c.start_tick < candidate_end
        }) {
            return Err(EditError::OverlapDetected);
        }
        let snap = self.state.clone();
        let id = self.state.next_id;
        self.state.next_id += 1;
        self.state.clips.insert(
            id,
            MediaClip {
                id,
                track_id,
                asset_id,
                start_tick,
                duration_ticks,
                source_in_tick,
                source_total_ticks,
            },
        );
        self.undo_stack.push(snap);
        self.redo_stack.clear();
        Ok(id)
    }

    /// Ripple trims a clip's right edge by `delta_ticks`, shifting downstream clips on the same track atomically.
    pub fn ripple_trim_end(&mut self, clip_id: ClipId, delta_ticks: i64) -> Result<(), EditError> {
        let clip = self.state.clips.get(&clip_id).ok_or(EditError::MissingClip(clip_id))?.clone();
        let new_dur_i = clip.duration_ticks as i128 + i128::from(delta_ticks);
        if new_dur_i <= 0 {
            return Err(EditError::InvalidRange("trimmed duration <= 0"));
        }
        let new_dur = new_dur_i as u64;
        if clip.source_in_tick + new_dur > clip.source_total_ticks {
            return Err(EditError::InvalidRange("exceeds source media length"));
        }
        let old_end = clip.end_tick();

        let mut next = self.state.clone();
        for c in next.clips.values_mut() {
            if c.track_id == clip.track_id && c.id != clip_id && c.start_tick >= old_end {
                let shifted = c.start_tick as i128 + i128::from(delta_ticks);
                if shifted < (clip.start_tick + new_dur) as i128 {
                    return Err(EditError::OverlapDetected);
                }
                c.start_tick = shifted as u64;
            }
        }
        next.clips.get_mut(&clip_id).unwrap().duration_ticks = new_dur;
        self.undo_stack.push(self.state.clone());
        self.state = next;
        self.redo_stack.clear();
        Ok(())
    }

    /// Roll edit adjusts the shared edit cut point between two abutting clips on the same track atomically.
    pub fn roll_edit(&mut self, left_id: ClipId, right_id: ClipId, delta_ticks: i64) -> Result<(), EditError> {
        let left = self.state.clips.get(&left_id).ok_or(EditError::MissingClip(left_id))?.clone();
        let right = self.state.clips.get(&right_id).ok_or(EditError::MissingClip(right_id))?.clone();
        if left.track_id != right.track_id || left.end_tick() != right.start_tick {
            return Err(EditError::InvalidRange("clips must be adjacent on same track"));
        }
        let new_left_dur = left.duration_ticks as i128 + i128::from(delta_ticks);
        let new_right_dur = right.duration_ticks as i128 - i128::from(delta_ticks);
        let new_right_src_in = right.source_in_tick as i128 + i128::from(delta_ticks);
        if new_left_dur <= 0 || new_right_dur <= 0 || new_right_src_in < 0 {
            return Err(EditError::InvalidRange("roll exceeded clip or source handle limits"));
        }
        if left.source_in_tick + new_left_dur as u64 > left.source_total_ticks
            || new_right_src_in as u64 + new_right_dur as u64 > right.source_total_ticks
        {
            return Err(EditError::InvalidRange("roll exceeded source media length"));
        }
        let snap = self.state.clone();
        {
            let l = self.state.clips.get_mut(&left_id).unwrap();
            l.duration_ticks = new_left_dur as u64;
        }
        {
            let r = self.state.clips.get_mut(&right_id).unwrap();
            r.start_tick = (right.start_tick as i128 + i128::from(delta_ticks)) as u64;
            r.duration_ticks = new_right_dur as u64;
            r.source_in_tick = new_right_src_in as u64;
        }
        self.undo_stack.push(snap);
        self.redo_stack.clear();
        Ok(())
    }

    pub fn razor_split(&mut self, clip_id: ClipId, split_tick: u64) -> Result<(ClipId, ClipId), EditError> {
        if self.state.clips.len() >= self.state.max_clips {
            return Err(EditError::ClipLimitExceeded);
        }
        let clip = self.state.clips.get(&clip_id).ok_or(EditError::MissingClip(clip_id))?.clone();
        if split_tick <= clip.start_tick || split_tick >= clip.end_tick() {
            return Err(EditError::InvalidRange("split point not strictly inside clip"));
        }
        let left_dur = split_tick - clip.start_tick;
        let right_dur = clip.duration_ticks - left_dur;
        let snap = self.state.clone();
        self.state.clips.get_mut(&clip_id).unwrap().duration_ticks = left_dur;
        let right_id = self.state.next_id;
        self.state.next_id += 1;
        self.state.clips.insert(
            right_id,
            MediaClip {
                id: right_id,
                track_id: clip.track_id,
                asset_id: clip.asset_id,
                start_tick: split_tick,
                duration_ticks: right_dur,
                source_in_tick: clip.source_in_tick + left_dur,
                source_total_ticks: clip.source_total_ticks,
            },
        );
        self.undo_stack.push(snap);
        self.redo_stack.clear();
        Ok((clip_id, right_id))
    }

    pub fn undo(&mut self) -> Result<(), EditError> {
        let prev = self.undo_stack.pop().ok_or(EditError::NothingToUndo)?;
        let cur = std::mem::replace(&mut self.state, prev);
        self.redo_stack.push(cur);
        Ok(())
    }

    pub fn redo(&mut self) -> Result<(), EditError> {
        let next = self.redo_stack.pop().ok_or(EditError::NothingToRedo)?;
        let cur = std::mem::replace(&mut self.state, next);
        self.undo_stack.push(cur);
        Ok(())
    }

    /// Resolves topmost active clip sample at `tick`, mapping source tick/frame identically under Proxy720p & Full4K.
    #[must_use]
    pub fn resolve_at_tick(
        &self,
        tick: u64,
        tier: ResolutionTier,
        w4k: usize,
        h4k: usize,
        wp: usize,
        hp: usize,
    ) -> Option<ResolvedSample> {
        let ticks_per_frame = self.state.ticks_per_sec / self.state.fps;
        let mut best: Option<&MediaClip> = None;
        for clip in self.state.clips.values() {
            if tick >= clip.start_tick && tick < clip.end_tick() {
                match best {
                    None => best = Some(clip),
                    Some(cur) if clip.track_id >= cur.track_id => best = Some(clip),
                    _ => {}
                }
            }
        }
        let clip = best?;
        let source_tick = clip.source_in_tick + (tick - clip.start_tick);
        let source_frame = source_tick / ticks_per_frame;
        let (width, height) = match tier {
            ResolutionTier::Full4K => (w4k, h4k),
            ResolutionTier::Proxy720p => (wp, hp),
        };
        Some(ResolvedSample {
            clip_id: clip.id,
            asset_id: clip.asset_id,
            source_tick,
            source_frame,
            width,
            height,
        })
    }
}
