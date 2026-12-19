//! Integer-tick multitrack timeline, proxy mapping, ripple trim, roll edit, razor split, and undo.

use std::collections::BTreeMap;
use std::fmt;

mod advanced_edit;

pub use advanced_edit::{IntegrityIssue, IntegrityReport};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
}

pub type TrackId = u64;
pub type ClipId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolutionTier {
    Full4K,
    Proxy720p,
}

/// How the outgoing shot hands over to the incoming shot during a transition.
/// [`NleTimeline::set_dissolve`] always places a [`TransitionKind::CrossDissolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TransitionKind {
    /// Linear-light mix of outgoing and incoming pictures.
    #[default]
    CrossDissolve,
    /// Outgoing fades to black over the first half, incoming fades up from
    /// black over the second half (linear light). Black at weight 0.5.
    DipToBlack,
    /// The incoming picture is revealed from the left edge; the split column
    /// moves left to right with the incoming weight.
    HorizontalWipe,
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
    kinds: BTreeMap<TrackId, TrackKind>,
    dissolves: BTreeMap<ClipId, u32>,
    /// Non-default transition kinds keyed like `dissolves`; absent means cross dissolve.
    transition_kinds: BTreeMap<ClipId, TransitionKind>,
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
                kinds: BTreeMap::new(),
                dissolves: BTreeMap::new(),
                transition_kinds: BTreeMap::new(),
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
        self.state
            .clips
            .values()
            .map(MediaClip::end_tick)
            .max()
            .unwrap_or(0)
    }

    /// Preserve the legacy A1, A2, ... convention. Use add_track_kind for arbitrary labels.
    pub fn add_track(&mut self, name: &str) -> Result<TrackId, EditError> {
        let audio = name
            .strip_prefix('A')
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
        self.add_track_kind(
            name,
            if audio {
                TrackKind::Audio
            } else {
                TrackKind::Video
            },
        )
    }

    pub fn add_track_kind(&mut self, name: &str, kind: TrackKind) -> Result<TrackId, EditError> {
        if self.state.tracks.len() >= self.state.max_tracks {
            return Err(EditError::TrackLimitExceeded);
        }
        let snap = self.state.clone();
        let id = self.state.next_id;
        self.state.next_id += 1;
        self.state.tracks.insert(id, name.to_string());
        self.state.kinds.insert(id, kind);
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
        if duration_ticks == 0
            || src_end > source_total_ticks
            || start_tick.checked_add(duration_ticks).is_none()
        {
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
        let clip = self
            .state
            .clips
            .get(&clip_id)
            .ok_or(EditError::MissingClip(clip_id))?
            .clone();
        let new_dur_i = clip.duration_ticks as i128 + i128::from(delta_ticks);
        if new_dur_i <= 0 {
            return Err(EditError::InvalidRange("trimmed duration <= 0"));
        }
        let new_dur =
            u64::try_from(new_dur_i).map_err(|_| EditError::InvalidRange("duration overflow"))?;
        let new_end = clip
            .start_tick
            .checked_add(new_dur)
            .ok_or(EditError::InvalidRange("timeline overflow"))?;
        if new_dur > clip.source_total_ticks - clip.source_in_tick {
            return Err(EditError::InvalidRange("exceeds source media length"));
        }
        let old_end = clip.end_tick();

        let mut next = self.state.clone();
        for c in next.clips.values_mut() {
            if c.track_id == clip.track_id && c.id != clip_id && c.start_tick >= old_end {
                let shifted = c.start_tick as i128 + i128::from(delta_ticks);
                if shifted < i128::from(new_end) {
                    return Err(EditError::OverlapDetected);
                }
                c.start_tick = u64::try_from(shifted)
                    .ok()
                    .filter(|start| start.checked_add(c.duration_ticks).is_some())
                    .ok_or(EditError::InvalidRange("downstream clip overflow"))?;
            }
        }
        next.clips.get_mut(&clip_id).unwrap().duration_ticks = new_dur;
        self.commit_edit(next)
    }

    /// Roll edit adjusts the shared edit cut point between two abutting clips on the same track atomically.
    pub fn roll_edit(
        &mut self,
        left_id: ClipId,
        right_id: ClipId,
        delta_ticks: i64,
    ) -> Result<(), EditError> {
        let left = self
            .state
            .clips
            .get(&left_id)
            .ok_or(EditError::MissingClip(left_id))?
            .clone();
        let right = self
            .state
            .clips
            .get(&right_id)
            .ok_or(EditError::MissingClip(right_id))?
            .clone();
        if left.track_id != right.track_id || left.end_tick() != right.start_tick {
            return Err(EditError::InvalidRange(
                "clips must be adjacent on same track",
            ));
        }
        let new_left_dur = left.duration_ticks as i128 + i128::from(delta_ticks);
        let new_right_dur = right.duration_ticks as i128 - i128::from(delta_ticks);
        let new_right_src_in = right.source_in_tick as i128 + i128::from(delta_ticks);
        if new_left_dur <= 0 || new_right_dur <= 0 || new_right_src_in < 0 {
            return Err(EditError::InvalidRange(
                "roll exceeded clip or source handle limits",
            ));
        }
        if i128::from(left.source_in_tick) + new_left_dur > i128::from(left.source_total_ticks)
            || new_right_src_in + new_right_dur > i128::from(right.source_total_ticks)
        {
            return Err(EditError::InvalidRange("roll exceeded source media length"));
        }
        let mut next = self.state.clone();
        next.clips.get_mut(&left_id).unwrap().duration_ticks = new_left_dur as u64;
        let r = next.clips.get_mut(&right_id).unwrap();
        r.start_tick = (i128::from(right.start_tick) + i128::from(delta_ticks)) as u64;
        r.duration_ticks = new_right_dur as u64;
        r.source_in_tick = new_right_src_in as u64;
        self.commit_edit(next)
    }

    pub fn razor_split(
        &mut self,
        clip_id: ClipId,
        split_tick: u64,
    ) -> Result<(ClipId, ClipId), EditError> {
        if self.state.clips.len() >= self.state.max_clips {
            return Err(EditError::ClipLimitExceeded);
        }
        let clip = self
            .state
            .clips
            .get(&clip_id)
            .ok_or(EditError::MissingClip(clip_id))?
            .clone();
        if split_tick <= clip.start_tick || split_tick >= clip.end_tick() {
            return Err(EditError::InvalidRange(
                "split point not strictly inside clip",
            ));
        }
        let left_dur = split_tick - clip.start_tick;
        let right_dur = clip.duration_ticks - left_dur;
        let mut next = self.state.clone();
        next.clips.get_mut(&clip_id).unwrap().duration_ticks = left_dur;
        let right_id = next.next_id;
        next.next_id += 1;
        next.clips.insert(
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
        self.commit_edit(next)?;
        Ok((clip_id, right_id))
    }

    /// Place a dissolve on the incoming clip, using outgoing source frames
    /// beyond the cut. Zero frames removes it. Editing either clip must keep
    /// enough media handles and leave the transition on a frame boundary.
    pub fn set_dissolve(&mut self, incoming: ClipId, frames: u32) -> Result<(), EditError> {
        self.set_transition(incoming, frames, TransitionKind::CrossDissolve)
    }

    /// Place a transition of `kind` on the incoming clip. Same frame-alignment
    /// and media-handle rules as [`Self::set_dissolve`]; zero frames removes it.
    pub fn set_transition(
        &mut self,
        incoming: ClipId,
        frames: u32,
        kind: TransitionKind,
    ) -> Result<(), EditError> {
        if !self.state.clips.contains_key(&incoming) {
            return Err(EditError::MissingClip(incoming));
        }
        let mut next = self.state.clone();
        if frames == 0 {
            next.dissolves.remove(&incoming);
            next.transition_kinds.remove(&incoming);
        } else {
            next.dissolves.insert(incoming, frames);
            if kind == TransitionKind::CrossDissolve {
                next.transition_kinds.remove(&incoming);
            } else {
                next.transition_kinds.insert(incoming, kind);
            }
        }
        self.commit_edit(next)
    }

    /// Kind and length in frames of the transition placed on `incoming`, if any.
    #[must_use]
    pub fn transition(&self, incoming: ClipId) -> Option<(TransitionKind, u32)> {
        let frames = *self.state.dissolves.get(&incoming)?;
        Some((self.state.transition_kind(incoming), frames))
    }

    fn commit_edit(&mut self, next: TimelineState) -> Result<(), EditError> {
        for (&incoming, &frames) in &next.dissolves {
            let (left, right) = next
                .cut(incoming)
                .ok_or(EditError::InvalidRange("expected adjacent video clips"))?;
            let step = next
                .frame_ticks()
                .ok_or(EditError::InvalidRange("invalid frame clock"))?;
            let span = u64::from(frames)
                .checked_mul(step)
                .ok_or(EditError::InvalidRange("transition overflow"))?;
            if !right.start_tick.is_multiple_of(step)
                || !right.source_in_tick.is_multiple_of(step)
                || !(left.source_in_tick + left.duration_ticks).is_multiple_of(step)
                || span > right.duration_ticks
                || span > left.source_total_ticks - left.source_in_tick - left.duration_ticks
            {
                return Err(EditError::InvalidRange(
                    "dissolve needs frame alignment and source handles",
                ));
            }
        }
        self.undo_stack
            .push(std::mem::replace(&mut self.state, next));
        self.redo_stack.clear();
        Ok(())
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

    /// Resolves the topmost active video sample (incoming at a cut) at `tick`, mapping source tick/frame identically under Proxy720p & Full4K.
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
        let ticks_per_frame = self.state.frame_ticks()?;
        let mut best: Option<&MediaClip> = None;
        for clip in self.state.clips.values() {
            if tick >= clip.start_tick
                && tick < clip.end_tick()
                && self.state.kinds[&clip.track_id] == TrackKind::Video
            {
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

    /// During a dissolve, sample the outgoing shot past its cut. For n
    /// transition frames the incoming weights run from 1/(n+1) to n/(n+1).
    #[must_use]
    pub fn resolve_mix_at_tick(
        &self,
        tick: u64,
        tier: ResolutionTier,
        full: (usize, usize),
        proxy: (usize, usize),
    ) -> Option<VideoMix> {
        let incoming = self.resolve_at_tick(tick, tier, full.0, full.1, proxy.0, proxy.1)?;
        let Some(&frames) = self.state.dissolves.get(&incoming.clip_id) else {
            return Some(VideoMix::cut(incoming));
        };
        let (left, right) = self.state.cut(incoming.clip_id)?;
        let elapsed = tick - right.start_tick;
        let step = self.state.frame_ticks()?;
        let frame = elapsed / step;
        if frame >= u64::from(frames) {
            return Some(VideoMix::cut(incoming));
        }
        let source_tick = left.source_in_tick + left.duration_ticks + elapsed;
        let outgoing = ResolvedSample {
            clip_id: left.id,
            asset_id: left.asset_id,
            source_tick,
            source_frame: source_tick / step,
            width: incoming.width,
            height: incoming.height,
        };
        Some(VideoMix {
            incoming,
            outgoing: Some(outgoing),
            incoming_weight: (frame + 1) as f64 / (u64::from(frames) + 1) as f64,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoMix {
    pub incoming: ResolvedSample,
    pub outgoing: Option<ResolvedSample>,
    pub incoming_weight: f64,
}

impl VideoMix {
    fn cut(incoming: ResolvedSample) -> Self {
        Self {
            incoming,
            outgoing: None,
            incoming_weight: 1.,
        }
    }
}

impl TimelineState {
    pub fn frame_ticks(&self) -> Option<u64> {
        if self.fps == 0 || self.ticks_per_sec == 0 || !self.ticks_per_sec.is_multiple_of(self.fps)
        {
            return None;
        }
        Some(self.ticks_per_sec / self.fps)
    }

    pub fn track_kind(&self, id: TrackId) -> Option<TrackKind> {
        self.kinds.get(&id).copied()
    }

    /// Transition kind used when `incoming` carries a transition (cross dissolve by default).
    #[must_use]
    pub fn transition_kind(&self, incoming: ClipId) -> TransitionKind {
        self.transition_kinds
            .get(&incoming)
            .copied()
            .unwrap_or_default()
    }

    fn cut(&self, incoming: ClipId) -> Option<(&MediaClip, &MediaClip)> {
        let right = self.clips.get(&incoming)?;
        if self.track_kind(right.track_id) != Some(TrackKind::Video) {
            return None;
        }
        let left = self
            .clips
            .values()
            .find(|c| c.track_id == right.track_id && c.end_tick() == right.start_tick)?;
        Some((left, right))
    }
}
