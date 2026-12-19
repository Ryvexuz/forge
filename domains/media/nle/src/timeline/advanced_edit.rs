//! Slip, slide, ripple delete, lift, insert and overwrite edits, plus a
//! structural integrity check for [`NleTimeline`].
//!
//! Every edit clones the current [`TimelineState`], edits the clone and
//! commits it through `NleTimeline::commit_edit`. A rejected edit leaves the
//! timeline untouched, and a committed one is a single undo/redo step.
//!
//! Edits that remove or move a clip drop any transition whose cut they
//! destroy: a transition keyed on a removed clip, or on a clip whose outgoing
//! neighbour no longer ends with the same source out-point. Edits that keep
//! every cut (slip, slide) never drop a transition; `commit_edit` rejects them
//! when a transition would lose its frame alignment or media handles.

use std::collections::BTreeMap;

use super::{ClipId, EditError, MediaClip, NleTimeline, TimelineState, TrackId, TrackKind};

/// One structural problem found by [`NleTimeline::check_integrity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntegrityIssue {
    /// Two clips on the same track cover a common tick.
    Overlap {
        track: TrackId,
        first: ClipId,
        second: ClipId,
    },
    /// A clip has no duration.
    ZeroDuration { clip: ClipId },
    /// `source_in + duration` exceeds the source length (or overflows).
    SourceWindowOverflow { clip: ClipId },
    /// `start + duration` overflows the tick range.
    TimelineOverflow { clip: ClipId },
    /// A clip sits on a track that does not exist.
    MissingTrack { clip: ClipId, track: TrackId },
    /// A clip is stored under a key other than its own id.
    IdMismatch { key: ClipId, clip: ClipId },
    /// A transition is keyed on a clip that has no adjacent outgoing video clip.
    TransitionWithoutCut { incoming: ClipId },
}

/// Result of [`NleTimeline::check_integrity`]. Empty means the timeline is sound.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IntegrityReport {
    pub issues: Vec<IntegrityIssue>,
}

impl IntegrityReport {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
    }
}

/// Content identity of the outgoing side of a cut: asset, source out-point and
/// source length. A cut is unchanged by an edit when its incoming clip still
/// has an outgoing neighbour with the same signature.
type CutSignature = (u32, u64, u64);

fn checked_end(clip: &MediaClip) -> Option<u64> {
    clip.start_tick.checked_add(clip.duration_ticks)
}

fn shift(value: u64, delta: i64, what: &'static str) -> Result<u64, EditError> {
    u64::try_from(i128::from(value) + i128::from(delta)).map_err(|_| EditError::InvalidRange(what))
}

fn validate_new_clip(
    at_tick: u64,
    duration_ticks: u64,
    source_in_tick: u64,
    source_total_ticks: u64,
) -> Result<u64, EditError> {
    if duration_ticks == 0 {
        return Err(EditError::InvalidRange("zero duration"));
    }
    let src_end = source_in_tick
        .checked_add(duration_ticks)
        .ok_or(EditError::InvalidRange("overflow"))?;
    if src_end > source_total_ticks {
        return Err(EditError::InvalidRange("exceeds source media length"));
    }
    at_tick
        .checked_add(duration_ticks)
        .ok_or(EditError::InvalidRange("timeline overflow"))
}

impl TimelineState {
    /// Overflow-safe twin of `TimelineState::cut`: the outgoing clip that
    /// ends exactly where the video clip `incoming` starts. Unlike `cut`, it
    /// never panics on a corrupted state, so the integrity check can use it.
    fn checked_cut(&self, incoming: ClipId) -> Option<&MediaClip> {
        let right = self.clips.get(&incoming)?;
        if self.track_kind(right.track_id) != Some(TrackKind::Video) {
            return None;
        }
        self.clips.values().find(|c| {
            c.id != incoming
                && c.track_id == right.track_id
                && checked_end(c) == Some(right.start_tick)
        })
    }

    fn outgoing_signature(&self, incoming: ClipId) -> Option<CutSignature> {
        self.checked_cut(incoming).map(|left| {
            (
                left.asset_id,
                left.source_in_tick.saturating_add(left.duration_ticks),
                left.source_total_ticks,
            )
        })
    }

    fn cut_signatures(&self) -> BTreeMap<ClipId, Option<CutSignature>> {
        self.dissolves
            .keys()
            .map(|&incoming| (incoming, self.outgoing_signature(incoming)))
            .collect()
    }

    /// Drops transitions whose incoming clip is gone or whose cut no longer
    /// matches the signature recorded before the edit.
    fn drop_broken_transitions(&mut self, before: &BTreeMap<ClipId, Option<CutSignature>>) {
        let broken: Vec<ClipId> = before
            .iter()
            .filter(|&(&incoming, sig)| {
                !self.clips.contains_key(&incoming) || self.outgoing_signature(incoming) != *sig
            })
            .map(|(&incoming, _)| incoming)
            .collect();
        for incoming in broken {
            self.dissolves.remove(&incoming);
            self.transition_kinds.remove(&incoming);
        }
    }

    fn allocate_clip(&mut self, mut clip: MediaClip) -> ClipId {
        let id = self.next_id;
        self.next_id += 1;
        clip.id = id;
        self.clips.insert(id, clip);
        id
    }

    fn overlaps_on_track(&self, track: TrackId) -> bool {
        let mut spans: Vec<(u64, u64)> = self
            .clips
            .values()
            .filter(|c| c.track_id == track)
            .map(|c| (c.start_tick, checked_end(c).unwrap_or(u64::MAX)))
            .collect();
        spans.sort_unstable();
        spans.windows(2).any(|w| w[1].0 < w[0].1)
    }

    fn integrity_issues(&self) -> Vec<IntegrityIssue> {
        let mut issues = Vec::new();
        for (&key, clip) in &self.clips {
            if key != clip.id {
                issues.push(IntegrityIssue::IdMismatch { key, clip: clip.id });
            }
            if !self.tracks.contains_key(&clip.track_id) {
                issues.push(IntegrityIssue::MissingTrack {
                    clip: key,
                    track: clip.track_id,
                });
            }
            if clip.duration_ticks == 0 {
                issues.push(IntegrityIssue::ZeroDuration { clip: key });
            }
            if clip
                .source_in_tick
                .checked_add(clip.duration_ticks)
                .is_none_or(|end| end > clip.source_total_ticks)
            {
                issues.push(IntegrityIssue::SourceWindowOverflow { clip: key });
            }
            if checked_end(clip).is_none() {
                issues.push(IntegrityIssue::TimelineOverflow { clip: key });
            }
        }
        let mut by_track: BTreeMap<TrackId, Vec<&MediaClip>> = BTreeMap::new();
        for clip in self.clips.values() {
            by_track.entry(clip.track_id).or_default().push(clip);
        }
        for (&track, clips) in &mut by_track {
            clips.sort_by_key(|c| (c.start_tick, c.id));
            // Track the clip reaching furthest right so far: it overlaps every
            // later clip that starts before its end.
            let mut reach: Option<(&MediaClip, u64)> = None;
            for &clip in clips.iter() {
                let end = checked_end(clip).unwrap_or(u64::MAX);
                if let Some((prev, prev_end)) = reach {
                    if clip.start_tick < prev_end && clip.duration_ticks > 0 {
                        issues.push(IntegrityIssue::Overlap {
                            track,
                            first: prev.id,
                            second: clip.id,
                        });
                    }
                    if end > prev_end {
                        reach = Some((clip, end));
                    }
                } else {
                    reach = Some((clip, end));
                }
            }
        }
        for &incoming in self.dissolves.keys() {
            if self.checked_cut(incoming).is_none() {
                issues.push(IntegrityIssue::TransitionWithoutCut { incoming });
            }
        }
        for &incoming in self.transition_kinds.keys() {
            if !self.dissolves.contains_key(&incoming) {
                issues.push(IntegrityIssue::TransitionWithoutCut { incoming });
            }
        }
        issues
    }
}

impl NleTimeline {
    fn clip_clone(&self, clip_id: ClipId) -> Result<MediaClip, EditError> {
        self.state
            .clips
            .get(&clip_id)
            .cloned()
            .ok_or(EditError::MissingClip(clip_id))
    }

    /// Slip edit: moves the source window under a clip by `delta_ticks`
    /// without changing its position or duration on the timeline.
    pub fn slip_edit(&mut self, clip_id: ClipId, delta_ticks: i64) -> Result<(), EditError> {
        let clip = self.clip_clone(clip_id)?;
        let new_in = shift(
            clip.source_in_tick,
            delta_ticks,
            "slip outside source window",
        )?;
        let src_end = new_in
            .checked_add(clip.duration_ticks)
            .ok_or(EditError::InvalidRange("overflow"))?;
        if src_end > clip.source_total_ticks {
            return Err(EditError::InvalidRange("slip exceeds source media length"));
        }
        let mut next = self.state.clone();
        next.clips.get_mut(&clip_id).unwrap().source_in_tick = new_in;
        self.commit_edit(next)
    }

    /// Slide edit: moves a clip by `delta_ticks` between the neighbours that
    /// abut it on its track. The left neighbour's duration changes by
    /// `+delta`; the right neighbour's start, duration and source in-point
    /// change by `+delta`, `-delta` and `+delta`. The slid clip keeps its
    /// duration and source window. A clip with only one abutting neighbour
    /// adjusts only that neighbour; a clip with none is rejected.
    pub fn slide_edit(&mut self, clip_id: ClipId, delta_ticks: i64) -> Result<(), EditError> {
        let clip = self.clip_clone(clip_id)?;
        let clip_end = checked_end(&clip).ok_or(EditError::InvalidRange("timeline overflow"))?;
        let left = self
            .state
            .clips
            .values()
            .find(|c| {
                c.track_id == clip.track_id
                    && c.id != clip_id
                    && checked_end(c) == Some(clip.start_tick)
            })
            .cloned();
        let right = self
            .state
            .clips
            .values()
            .find(|c| c.track_id == clip.track_id && c.id != clip_id && c.start_tick == clip_end)
            .cloned();
        if left.is_none() && right.is_none() {
            return Err(EditError::InvalidRange("slide needs an abutting neighbour"));
        }
        let new_start = shift(clip.start_tick, delta_ticks, "slide before timeline start")?;
        new_start
            .checked_add(clip.duration_ticks)
            .ok_or(EditError::InvalidRange("timeline overflow"))?;

        let mut next = self.state.clone();
        next.clips.get_mut(&clip_id).unwrap().start_tick = new_start;
        if let Some(left) = &left {
            let dur = shift(left.duration_ticks, delta_ticks, "slide exhausts left clip")?;
            if dur == 0 {
                return Err(EditError::InvalidRange("slide exhausts left clip"));
            }
            let src_end = left
                .source_in_tick
                .checked_add(dur)
                .ok_or(EditError::InvalidRange("overflow"))?;
            if src_end > left.source_total_ticks {
                return Err(EditError::InvalidRange("slide exhausts left source handle"));
            }
            next.clips.get_mut(&left.id).unwrap().duration_ticks = dur;
        }
        if let Some(right) = &right {
            let dur = i128::from(right.duration_ticks) - i128::from(delta_ticks);
            if dur <= 0 {
                return Err(EditError::InvalidRange("slide exhausts right clip"));
            }
            let src_in = shift(
                right.source_in_tick,
                delta_ticks,
                "slide exhausts right source handle",
            )?;
            let start = shift(right.start_tick, delta_ticks, "slide before timeline start")?;
            // Source out-point and timeline end are unchanged, so both stay in range.
            let r = next.clips.get_mut(&right.id).unwrap();
            r.start_tick = start;
            r.duration_ticks = dur as u64;
            r.source_in_tick = src_in;
        }
        if next.overlaps_on_track(clip.track_id) {
            return Err(EditError::OverlapDetected);
        }
        self.commit_edit(next)
    }

    /// Ripple delete: removes a clip and pulls every later clip on its track
    /// left by the clip's duration, closing the gap.
    pub fn ripple_delete(&mut self, clip_id: ClipId) -> Result<(), EditError> {
        let clip = self.clip_clone(clip_id)?;
        let clip_end = checked_end(&clip).ok_or(EditError::InvalidRange("timeline overflow"))?;
        let before = self.state.cut_signatures();
        let mut next = self.state.clone();
        next.clips.remove(&clip_id);
        for c in next.clips.values_mut() {
            if c.track_id == clip.track_id && c.start_tick >= clip_end {
                c.start_tick -= clip.duration_ticks;
            }
        }
        next.drop_broken_transitions(&before);
        self.commit_edit(next)
    }

    /// Lift: removes a clip and leaves its gap in place.
    pub fn lift(&mut self, clip_id: ClipId) -> Result<(), EditError> {
        self.clip_clone(clip_id)?;
        let before = self.state.cut_signatures();
        let mut next = self.state.clone();
        next.clips.remove(&clip_id);
        next.drop_broken_transitions(&before);
        self.commit_edit(next)
    }

    /// Insert edit: places a new clip at `at_tick` and pushes every clip on the
    /// track at or after `at_tick` right by `duration_ticks`. A clip spanning
    /// `at_tick` is split there first, exactly like
    /// [`NleTimeline::razor_split`].
    pub fn insert_edit(
        &mut self,
        track_id: TrackId,
        asset_id: u32,
        at_tick: u64,
        duration_ticks: u64,
        source_in_tick: u64,
        source_total_ticks: u64,
    ) -> Result<ClipId, EditError> {
        if !self.state.tracks.contains_key(&track_id) {
            return Err(EditError::MissingTrack(track_id));
        }
        validate_new_clip(at_tick, duration_ticks, source_in_tick, source_total_ticks)?;
        let before = self.state.cut_signatures();
        let mut next = self.state.clone();
        let spanning = next
            .clips
            .values()
            .find(|c| {
                c.track_id == track_id
                    && c.start_tick < at_tick
                    && checked_end(c).is_some_and(|end| at_tick < end)
            })
            .cloned();
        if let Some(clip) = spanning {
            let left_dur = at_tick - clip.start_tick;
            next.clips.get_mut(&clip.id).unwrap().duration_ticks = left_dur;
            next.allocate_clip(MediaClip {
                start_tick: at_tick,
                duration_ticks: clip.duration_ticks - left_dur,
                source_in_tick: clip.source_in_tick + left_dur,
                ..clip
            });
        }
        for c in next.clips.values_mut() {
            if c.track_id == track_id && c.start_tick >= at_tick {
                c.start_tick = c
                    .start_tick
                    .checked_add(duration_ticks)
                    .filter(|start| start.checked_add(c.duration_ticks).is_some())
                    .ok_or(EditError::InvalidRange("downstream clip overflow"))?;
            }
        }
        let id = next.allocate_clip(MediaClip {
            id: 0,
            track_id,
            asset_id,
            start_tick: at_tick,
            duration_ticks,
            source_in_tick,
            source_total_ticks,
        });
        if next.clips.len() > next.max_clips {
            return Err(EditError::ClipLimitExceeded);
        }
        next.drop_broken_transitions(&before);
        self.commit_edit(next)?;
        Ok(id)
    }

    /// Overwrite edit: places a new clip over `[at_tick, at_tick + duration)`
    /// on the track, trimming, splitting or removing whatever it covers.
    /// Nothing outside that range moves.
    pub fn overwrite_edit(
        &mut self,
        track_id: TrackId,
        asset_id: u32,
        at_tick: u64,
        duration_ticks: u64,
        source_in_tick: u64,
        source_total_ticks: u64,
    ) -> Result<ClipId, EditError> {
        if !self.state.tracks.contains_key(&track_id) {
            return Err(EditError::MissingTrack(track_id));
        }
        let end = validate_new_clip(at_tick, duration_ticks, source_in_tick, source_total_ticks)?;
        let before = self.state.cut_signatures();
        let mut next = self.state.clone();
        let covered: Vec<MediaClip> = next
            .clips
            .values()
            .filter(|c| {
                c.track_id == track_id
                    && c.start_tick < end
                    && checked_end(c).is_some_and(|c_end| at_tick < c_end)
            })
            .cloned()
            .collect();
        for clip in covered {
            let clip_end = clip.end_tick();
            let keeps_head = clip.start_tick < at_tick;
            let keeps_tail = clip_end > end;
            if keeps_tail {
                let cut = end - clip.start_tick;
                let tail = MediaClip {
                    start_tick: end,
                    duration_ticks: clip_end - end,
                    source_in_tick: clip.source_in_tick + cut,
                    ..clip.clone()
                };
                if keeps_head {
                    next.allocate_clip(tail);
                } else {
                    next.clips.insert(clip.id, tail);
                }
            }
            if keeps_head {
                next.clips.get_mut(&clip.id).unwrap().duration_ticks = at_tick - clip.start_tick;
            } else if !keeps_tail {
                next.clips.remove(&clip.id);
            }
        }
        let id = next.allocate_clip(MediaClip {
            id: 0,
            track_id,
            asset_id,
            start_tick: at_tick,
            duration_ticks,
            source_in_tick,
            source_total_ticks,
        });
        if next.clips.len() > next.max_clips {
            return Err(EditError::ClipLimitExceeded);
        }
        next.drop_broken_transitions(&before);
        self.commit_edit(next)?;
        Ok(id)
    }

    /// Reports structural problems: overlaps per track, zero durations,
    /// source-window and tick overflow, clips on missing tracks and
    /// transitions without an adjacent cut. A timeline built only through
    /// [`NleTimeline`]'s edit methods always yields an empty report.
    #[must_use]
    pub fn check_integrity(&self) -> IntegrityReport {
        IntegrityReport {
            issues: self.state.integrity_issues(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two abutting video clips with a one-frame dissolve on the second.
    fn sound() -> (NleTimeline, TrackId, ClipId, ClipId) {
        let mut tl = NleTimeline::new(60000, 30, 2, 8);
        let v = tl.add_track("V1").unwrap();
        let a = tl.add_clip(v, 1, 0, 4000, 0, 8000).unwrap();
        let b = tl.add_clip(v, 2, 4000, 4000, 0, 8000).unwrap();
        tl.set_dissolve(b, 1).unwrap();
        assert!(tl.check_integrity().is_clean());
        (tl, v, a, b)
    }

    #[test]
    fn integrity_reports_each_corruption() {
        let (mut tl, v, a, b) = sound();
        tl.state.clips.get_mut(&a).unwrap().duration_ticks = 5000;
        assert_eq!(
            tl.check_integrity().issues,
            vec![
                IntegrityIssue::Overlap {
                    track: v,
                    first: a,
                    second: b,
                },
                IntegrityIssue::TransitionWithoutCut { incoming: b },
            ]
        );

        let (mut tl, _, a, _) = sound();
        tl.state.clips.get_mut(&a).unwrap().duration_ticks = 0;
        let issues = tl.check_integrity().issues;
        assert!(issues.contains(&IntegrityIssue::ZeroDuration { clip: a }));

        let (mut tl, _, _, b) = sound();
        tl.state.clips.get_mut(&b).unwrap().source_in_tick = 4001;
        assert_eq!(
            tl.check_integrity().issues,
            vec![IntegrityIssue::SourceWindowOverflow { clip: b }]
        );

        let (mut tl, _, _, b) = sound();
        let clip = tl.state.clips.get_mut(&b).unwrap();
        clip.start_tick = u64::MAX - 1;
        let issues = tl.check_integrity().issues;
        assert!(issues.contains(&IntegrityIssue::TimelineOverflow { clip: b }));
        assert!(issues.contains(&IntegrityIssue::TransitionWithoutCut { incoming: b }));

        let (mut tl, v, a, _) = sound();
        tl.state.clips.get_mut(&a).unwrap().track_id = 77;
        let issues = tl.check_integrity().issues;
        assert!(issues.contains(&IntegrityIssue::MissingTrack { clip: a, track: 77 }));
        tl.state.clips.get_mut(&a).unwrap().track_id = v;
        tl.state.clips.get_mut(&a).unwrap().id = 99;
        assert_eq!(
            tl.check_integrity().issues,
            vec![IntegrityIssue::IdMismatch { key: a, clip: 99 }]
        );
    }

    #[test]
    fn integrity_reports_overlaps_hidden_behind_a_long_clip() {
        let mut tl = NleTimeline::new(60000, 30, 1, 8);
        let v = tl.add_track("V1").unwrap();
        let long = tl.add_clip(v, 1, 0, 2000, 0, 20000).unwrap();
        let x = tl.add_clip(v, 2, 4000, 2000, 0, 2000).unwrap();
        let y = tl.add_clip(v, 3, 8000, 2000, 0, 2000).unwrap();
        tl.state.clips.get_mut(&long).unwrap().duration_ticks = 12000;
        assert_eq!(
            tl.check_integrity().issues,
            vec![
                IntegrityIssue::Overlap {
                    track: v,
                    first: long,
                    second: x,
                },
                IntegrityIssue::Overlap {
                    track: v,
                    first: long,
                    second: y,
                },
            ]
        );
    }

    #[test]
    fn integrity_reports_transition_on_missing_clip_or_stray_kind() {
        let (mut tl, _, _, b) = sound();
        tl.state.clips.remove(&b);
        assert_eq!(
            tl.check_integrity().issues,
            vec![IntegrityIssue::TransitionWithoutCut { incoming: b }]
        );
        let (mut tl, _, a, _) = sound();
        tl.state
            .transition_kinds
            .insert(a, super::super::TransitionKind::DipToBlack);
        assert_eq!(
            tl.check_integrity().issues,
            vec![IntegrityIssue::TransitionWithoutCut { incoming: a }]
        );
    }
}
