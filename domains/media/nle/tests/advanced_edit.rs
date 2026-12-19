//! Slip, slide, ripple delete, lift, insert and overwrite edits and the
//! timeline integrity check.

use nle::{ClipId, EditError, MediaClip, NleTimeline, TimelineState, TrackId};

/// 60000 ticks/s at 30 fps: one frame is 2000 ticks.
const F: u64 = 2000;

struct Fixture {
    tl: NleTimeline,
    v: TrackId,
    a: ClipId,
    b: ClipId,
    c: ClipId,
}

/// Three abutting clips on V1: A [0, 6000), B [6000, 12000), C [12000, 18000).
fn fixture() -> Fixture {
    let mut tl = NleTimeline::new(60000, 30, 4, 64);
    let v = tl.add_track("V1").unwrap();
    let a = tl.add_clip(v, 1, 0, 3 * F, 0, 10 * F).unwrap();
    let b = tl.add_clip(v, 2, 3 * F, 3 * F, 2 * F, 10 * F).unwrap();
    let c = tl.add_clip(v, 3, 6 * F, 3 * F, F, 10 * F).unwrap();
    Fixture { tl, v, a, b, c }
}

fn clip(tl: &NleTimeline, id: ClipId) -> MediaClip {
    tl.state().clips[&id].clone()
}

fn span(tl: &NleTimeline, id: ClipId) -> (u64, u64, u64) {
    let c = clip(tl, id);
    (c.start_tick, c.duration_ticks, c.source_in_tick)
}

fn clips_on(tl: &NleTimeline, track: TrackId) -> Vec<(u32, u64, u64, u64)> {
    let mut out: Vec<_> = tl
        .state()
        .clips
        .values()
        .filter(|c| c.track_id == track)
        .map(|c| (c.asset_id, c.start_tick, c.duration_ticks, c.source_in_tick))
        .collect();
    out.sort_by_key(|c| c.1);
    out
}

fn assert_clean(tl: &NleTimeline) {
    let report = tl.check_integrity();
    assert!(report.is_clean(), "integrity issues: {:?}", report.issues);
}

/// Asserts `edit` fails with `expected` and leaves the whole timeline
/// (state and undo/redo stacks) unchanged.
fn assert_rejected<T: std::fmt::Debug>(
    tl: &mut NleTimeline,
    expected: &EditError,
    edit: impl FnOnce(&mut NleTimeline) -> Result<T, EditError>,
) {
    let before = tl.clone();
    let err = edit(tl).unwrap_err();
    assert_eq!(&err, expected);
    assert_eq!(*tl, before);
}

/// Asserts undo restores `before` exactly and redo restores the edited state.
fn assert_undo_redo(tl: &mut NleTimeline, before: &TimelineState) {
    let after = tl.state().clone();
    tl.undo().unwrap();
    assert_eq!(tl.state(), before);
    tl.redo().unwrap();
    assert_eq!(tl.state(), &after);
}

// ---------------------------------------------------------------- slip

#[test]
fn slip_shifts_only_source_in() {
    let mut f = fixture();
    f.tl.slip_edit(f.b, 2 * F as i64).unwrap();
    assert_eq!(span(&f.tl, f.b), (3 * F, 3 * F, 4 * F));
    f.tl.slip_edit(f.b, -(4 * F as i64)).unwrap();
    assert_eq!(span(&f.tl, f.b), (3 * F, 3 * F, 0));
    assert_eq!(span(&f.tl, f.a), (0, 3 * F, 0));
    assert_eq!(span(&f.tl, f.c), (6 * F, 3 * F, F));
    assert_clean(&f.tl);
}

#[test]
fn slip_undo_restores_state_exactly() {
    let mut f = fixture();
    let before = f.tl.state().clone();
    f.tl.slip_edit(f.c, 1500).unwrap();
    assert_undo_redo(&mut f.tl, &before);
}

#[test]
fn slip_rejects_handle_exhaustion_at_both_ends() {
    let mut f = fixture();
    let b = f.b;
    // B: source_in 4000, duration 6000, source_total 20000 -> 10000 tail handle.
    f.tl.slip_edit(b, 5 * F as i64).unwrap();
    f.tl.undo().unwrap();
    let err = EditError::InvalidRange("slip exceeds source media length");
    assert_rejected(&mut f.tl, &err, |tl| tl.slip_edit(b, 5 * F as i64 + 1));
    let err = EditError::InvalidRange("slip outside source window");
    assert_rejected(&mut f.tl, &err, |tl| tl.slip_edit(b, -(2 * F as i64) - 1));
    assert_rejected(&mut f.tl, &err, |tl| tl.slip_edit(b, i64::MIN));
}

#[test]
fn slip_rejects_u64_max_adjacent_source_overflow() {
    let mut tl = NleTimeline::new(60000, 30, 1, 4);
    let v = tl.add_track("V1").unwrap();
    let x = tl
        .add_clip(v, 1, 0, 1000, u64::MAX - 2000, u64::MAX)
        .unwrap();
    tl.slip_edit(x, 1000).unwrap();
    assert_eq!(clip(&tl, x).source_in_tick, u64::MAX - 1000);
    tl.undo().unwrap();
    let err = EditError::InvalidRange("overflow");
    assert_rejected(&mut tl, &err, |tl| tl.slip_edit(x, 1001));
    let err = EditError::InvalidRange("slip outside source window");
    assert_rejected(&mut tl, &err, |tl| tl.slip_edit(x, i64::MAX));
}

// ---------------------------------------------------------------- slide

#[test]
fn slide_moves_clip_between_both_neighbours() {
    let mut f = fixture();
    f.tl.slide_edit(f.b, F as i64).unwrap();
    assert_eq!(span(&f.tl, f.a), (0, 4 * F, 0));
    assert_eq!(span(&f.tl, f.b), (4 * F, 3 * F, 2 * F));
    assert_eq!(span(&f.tl, f.c), (7 * F, 2 * F, 2 * F));
    assert_clean(&f.tl);

    f.tl.slide_edit(f.b, -(2 * F as i64)).unwrap();
    assert_eq!(span(&f.tl, f.a), (0, 2 * F, 0));
    assert_eq!(span(&f.tl, f.b), (2 * F, 3 * F, 2 * F));
    assert_eq!(span(&f.tl, f.c), (5 * F, 4 * F, 0));
    assert_eq!(f.tl.total_duration_ticks(), 9 * F);
    assert_clean(&f.tl);
}

#[test]
fn slide_undo_restores_state_exactly() {
    let mut f = fixture();
    let before = f.tl.state().clone();
    f.tl.slide_edit(f.b, -(F as i64)).unwrap();
    assert_undo_redo(&mut f.tl, &before);
}

#[test]
fn slide_with_one_neighbour_adjusts_only_that_neighbour() {
    let mut f = fixture();
    // C has only a left neighbour (B).
    f.tl.slide_edit(f.c, F as i64).unwrap();
    assert_eq!(span(&f.tl, f.b), (3 * F, 4 * F, 2 * F));
    assert_eq!(span(&f.tl, f.c), (7 * F, 3 * F, F));
    f.tl.undo().unwrap();
    // A has only a right neighbour (B); A cannot move before tick 0.
    let a = f.a;
    let err = EditError::InvalidRange("slide before timeline start");
    assert_rejected(&mut f.tl, &err, |tl| tl.slide_edit(a, -1));
    f.tl.slide_edit(f.a, F as i64).unwrap();
    assert_eq!(span(&f.tl, f.a), (F, 3 * F, 0));
    assert_eq!(span(&f.tl, f.b), (4 * F, 2 * F, 3 * F));
    assert_eq!(span(&f.tl, f.c), (6 * F, 3 * F, F));
    assert_clean(&f.tl);
}

#[test]
fn slide_without_neighbours_or_into_a_gap_clip_is_rejected() {
    let mut tl = NleTimeline::new(60000, 30, 1, 8);
    let v = tl.add_track("V1").unwrap();
    let lone = tl.add_clip(v, 1, 0, 2 * F, 0, 10 * F).unwrap();
    let err = EditError::InvalidRange("slide needs an abutting neighbour");
    assert_rejected(&mut tl, &err, |tl| tl.slide_edit(lone, F as i64));

    // X | Y abut, Z sits one frame after Y: sliding Y right by two frames
    // would run it into Z.
    tl.add_clip(v, 2, 10 * F, 2 * F, 0, 10 * F).unwrap();
    let y = tl.add_clip(v, 3, 12 * F, 2 * F, 0, 10 * F).unwrap();
    tl.add_clip(v, 4, 15 * F, 2 * F, 0, 10 * F).unwrap();
    assert_rejected(&mut tl, &EditError::OverlapDetected, |tl| {
        tl.slide_edit(y, 2 * F as i64)
    });
    tl.slide_edit(y, F as i64).unwrap();
    assert_clean(&tl);
}

#[test]
fn slide_rejects_exhausted_neighbours_and_handles() {
    let mut f = fixture();
    let b = f.b;
    // Right neighbour C would reach zero duration.
    let err = EditError::InvalidRange("slide exhausts right clip");
    assert_rejected(&mut f.tl, &err, |tl| tl.slide_edit(b, 3 * F as i64));
    // Left neighbour A would reach zero duration.
    let err = EditError::InvalidRange("slide exhausts left clip");
    assert_rejected(&mut f.tl, &err, |tl| tl.slide_edit(b, -(3 * F as i64)));
    // C has source_in 2000: sliding left by more exhausts its head handle.
    let err = EditError::InvalidRange("slide exhausts right source handle");
    assert_rejected(&mut f.tl, &err, |tl| tl.slide_edit(b, -(F as i64) - 1));
    // A has 14000 ticks of tail handle (6000 used of 20000).
    let mut g = fixture();
    g.tl.slip_edit(g.a, 7 * F as i64 - 1).unwrap();
    let gb = g.b;
    let err = EditError::InvalidRange("slide exhausts left source handle");
    assert_rejected(&mut g.tl, &err, |tl| tl.slide_edit(gb, 2));
    assert_rejected(&mut g.tl, &err, |tl| tl.slide_edit(gb, i64::MAX));
}

#[test]
fn slide_that_breaks_a_dissolve_is_rejected_by_commit() {
    let mut tl = NleTimeline::new(60000, 30, 1, 8);
    let v = tl.add_track("V1").unwrap();
    // A uses [0, 6000) of an 8000-tick source: one frame of tail handle.
    let a = tl.add_clip(v, 1, 0, 3 * F, 0, 4 * F).unwrap();
    let b = tl.add_clip(v, 2, 3 * F, 3 * F, 2 * F, 10 * F).unwrap();
    tl.add_clip(v, 3, 6 * F, 3 * F, F, 10 * F).unwrap();
    tl.set_dissolve(b, 1).unwrap();
    let handles = EditError::InvalidRange("dissolve needs frame alignment and source handles");
    // Sliding B right by a frame consumes A's only handle frame.
    assert_rejected(&mut tl, &handles, |tl| tl.slide_edit(b, F as i64));
    // Sliding by half a frame breaks frame alignment of the cut.
    assert_rejected(&mut tl, &handles, |tl| tl.slide_edit(b, -1000));
    // A whole-frame slide left keeps both.
    tl.slide_edit(b, -(F as i64)).unwrap();
    assert_eq!(tl.transition(b).map(|t| t.1), Some(1));
    assert_eq!(clip(&tl, a).duration_ticks, 2 * F);
    assert_clean(&tl);
}

// ---------------------------------------------------------------- ripple delete / lift

#[test]
fn ripple_delete_closes_the_gap_on_its_track_only() {
    let mut f = fixture();
    let other = f.tl.add_track("V2").unwrap();
    let o = f.tl.add_clip(other, 9, 9 * F, F, 0, F).unwrap();
    let before = f.tl.state().clone();
    f.tl.ripple_delete(f.b).unwrap();
    assert!(!f.tl.state().clips.contains_key(&f.b));
    assert_eq!(span(&f.tl, f.a), (0, 3 * F, 0));
    assert_eq!(span(&f.tl, f.c), (3 * F, 3 * F, F));
    assert_eq!(span(&f.tl, o), (9 * F, F, 0));
    assert_clean(&f.tl);
    assert_undo_redo(&mut f.tl, &before);
}

#[test]
fn ripple_delete_drops_transitions_on_removed_clip_and_orphaned_neighbour() {
    let mut f = fixture();
    f.tl.set_dissolve(f.b, 1).unwrap();
    f.tl.set_dissolve(f.c, 1).unwrap();
    let before = f.tl.state().clone();
    f.tl.ripple_delete(f.b).unwrap();
    assert_eq!(f.tl.transition(f.b), None);
    assert_eq!(f.tl.transition(f.c), None);
    assert_clean(&f.tl);
    assert_undo_redo(&mut f.tl, &before);
    f.tl.undo().unwrap();
    assert_eq!(f.tl.transition(f.c).map(|t| t.1), Some(1));
}

#[test]
fn ripple_delete_keeps_unrelated_downstream_transitions() {
    let mut f = fixture();
    let d = f.tl.add_clip(f.v, 4, 9 * F, 2 * F, 0, 4 * F).unwrap();
    f.tl.set_dissolve(d, 1).unwrap();
    f.tl.ripple_delete(f.a).unwrap();
    assert_eq!(span(&f.tl, d), (6 * F, 2 * F, 0));
    assert_eq!(f.tl.transition(d).map(|t| t.1), Some(1));
    assert_clean(&f.tl);
}

#[test]
fn lift_leaves_the_gap_and_drops_broken_transitions() {
    let mut f = fixture();
    f.tl.set_dissolve(f.c, 1).unwrap();
    let before = f.tl.state().clone();
    f.tl.lift(f.b).unwrap();
    assert!(!f.tl.state().clips.contains_key(&f.b));
    assert_eq!(span(&f.tl, f.a), (0, 3 * F, 0));
    assert_eq!(span(&f.tl, f.c), (6 * F, 3 * F, F));
    assert_eq!(f.tl.transition(f.c), None);
    assert_eq!(f.tl.total_duration_ticks(), 9 * F);
    assert_clean(&f.tl);
    assert_undo_redo(&mut f.tl, &before);
}

#[test]
fn missing_clips_and_tracks_are_rejected_without_change() {
    let mut f = fixture();
    let missing = 999;
    let err = EditError::MissingClip(missing);
    assert_rejected(&mut f.tl, &err, |tl| tl.slip_edit(missing, 1));
    assert_rejected(&mut f.tl, &err, |tl| tl.slide_edit(missing, 1));
    assert_rejected(&mut f.tl, &err, |tl| tl.ripple_delete(missing));
    assert_rejected(&mut f.tl, &err, |tl| tl.lift(missing));
    let err = EditError::MissingTrack(missing);
    assert_rejected(&mut f.tl, &err, |tl| tl.insert_edit(missing, 1, 0, F, 0, F));
    assert_rejected(&mut f.tl, &err, |tl| {
        tl.overwrite_edit(missing, 1, 0, F, 0, F)
    });
}

// ---------------------------------------------------------------- insert

#[test]
fn insert_at_a_cut_pushes_downstream_clips() {
    let mut f = fixture();
    let before = f.tl.state().clone();
    let n =
        f.tl.insert_edit(f.v, 7, 3 * F, 2 * F, 5 * F, 10 * F)
            .unwrap();
    assert_eq!(span(&f.tl, n), (3 * F, 2 * F, 5 * F));
    assert_eq!(clip(&f.tl, n).asset_id, 7);
    assert_eq!(span(&f.tl, f.a), (0, 3 * F, 0));
    assert_eq!(span(&f.tl, f.b), (5 * F, 3 * F, 2 * F));
    assert_eq!(span(&f.tl, f.c), (8 * F, 3 * F, F));
    assert_eq!(f.tl.total_duration_ticks(), 11 * F);
    assert_clean(&f.tl);
    assert_undo_redo(&mut f.tl, &before);
}

#[test]
fn insert_inside_a_clip_splits_with_source_continuity() {
    let mut f = fixture();
    // Split B (source 4000..10000) at tick 7000, i.e. 1000 ticks in.
    let n = f.tl.insert_edit(f.v, 7, 7000, 500, 0, 500).unwrap();
    assert_eq!(
        clips_on(&f.tl, f.v),
        vec![
            (1, 0, 6000, 0),
            (2, 6000, 1000, 4000),
            (7, 7000, 500, 0),
            (2, 7500, 5000, 5000),
            (3, 12500, 6000, 2000),
        ]
    );
    assert_eq!(span(&f.tl, f.b), (6000, 1000, 4000));
    assert_eq!(span(&f.tl, n), (7000, 500, 0));
    assert_clean(&f.tl);
}

#[test]
fn insert_matches_razor_split_arithmetic() {
    let mut via_insert = fixture();
    let mut via_razor = fixture();
    via_insert
        .tl
        .insert_edit(via_insert.v, 7, 7000, F, 0, F)
        .unwrap();
    let (_, right) = via_razor.tl.razor_split(via_razor.b, 7000).unwrap();
    let razor_right = clip(&via_razor.tl, right);
    let insert_right = via_insert
        .tl
        .state()
        .clips
        .values()
        .find(|c| c.asset_id == 2 && c.start_tick == 7000 + F)
        .unwrap()
        .clone();
    assert_eq!(insert_right.duration_ticks, razor_right.duration_ticks);
    assert_eq!(insert_right.source_in_tick, razor_right.source_in_tick);
    assert_eq!(
        insert_right.source_total_ticks,
        razor_right.source_total_ticks
    );
    assert_eq!(
        clip(&via_insert.tl, via_insert.b),
        clip(&via_razor.tl, via_razor.b)
    );
}

#[test]
fn insert_respects_max_clips() {
    let mut tl = NleTimeline::new(60000, 30, 1, 4);
    let v = tl.add_track("V1").unwrap();
    tl.add_clip(v, 1, 0, 3 * F, 0, 10 * F).unwrap();
    tl.add_clip(v, 2, 3 * F, 3 * F, 0, 10 * F).unwrap();
    tl.add_clip(v, 3, 6 * F, 3 * F, 0, 10 * F).unwrap();
    // A split plus the new clip would make five.
    assert_rejected(&mut tl, &EditError::ClipLimitExceeded, |tl| {
        tl.insert_edit(v, 4, F, F, 0, F)
    });
    // At a cut only the new clip is added: exactly four.
    tl.insert_edit(v, 4, 3 * F, F, 0, F).unwrap();
    assert_eq!(tl.state().clips.len(), 4);
    assert_rejected(&mut tl, &EditError::ClipLimitExceeded, |tl| {
        tl.insert_edit(v, 5, 0, F, 0, F)
    });
}

#[test]
fn insert_rejects_overflow_near_u64_max() {
    let mut tl = NleTimeline::new(60000, 30, 1, 8);
    let v = tl.add_track("V1").unwrap();
    tl.add_clip(v, 1, 0, F, 0, F).unwrap();
    tl.add_clip(v, 2, u64::MAX - 1000, 1000, 0, 1000).unwrap();
    let err = EditError::InvalidRange("downstream clip overflow");
    assert_rejected(&mut tl, &err, |tl| tl.insert_edit(v, 3, F, 1, 0, 1));
    let err = EditError::InvalidRange("timeline overflow");
    assert_rejected(&mut tl, &err, |tl| {
        tl.insert_edit(v, 3, u64::MAX - 10, 11, 0, 11)
    });
    let err = EditError::InvalidRange("overflow");
    assert_rejected(&mut tl, &err, |tl| {
        tl.insert_edit(v, 3, F, 2, u64::MAX - 1, u64::MAX)
    });
    let err = EditError::InvalidRange("exceeds source media length");
    assert_rejected(&mut tl, &err, |tl| tl.insert_edit(v, 3, F, 2, 1, 2));
    let err = EditError::InvalidRange("zero duration");
    assert_rejected(&mut tl, &err, |tl| tl.insert_edit(v, 3, F, 0, 0, 2));
}

#[test]
fn insert_drops_a_transition_whose_cut_it_replaces_and_keeps_split_cuts() {
    let mut f = fixture();
    f.tl.set_dissolve(f.b, 1).unwrap();
    f.tl.set_dissolve(f.c, 1).unwrap();
    // Inserting at the A|B cut replaces it; splitting B keeps the B|C cut's
    // outgoing source out-point, so C's dissolve stays.
    f.tl.insert_edit(f.v, 7, 3 * F, F, 0, 4 * F).unwrap();
    assert_eq!(f.tl.transition(f.b), None);
    assert_eq!(f.tl.transition(f.c).map(|t| t.1), Some(1));
    f.tl.insert_edit(f.v, 8, 5 * F, F, 0, 4 * F).unwrap();
    assert_eq!(f.tl.transition(f.c).map(|t| t.1), Some(1));
    assert_eq!(span(&f.tl, f.c), (8 * F, 3 * F, F));
    assert_clean(&f.tl);
}

// ---------------------------------------------------------------- overwrite

#[test]
fn overwrite_across_three_clips() {
    let mut f = fixture();
    let before = f.tl.state().clone();
    // [3000, 15000) covers A's tail, all of B and C's head.
    let n =
        f.tl.overwrite_edit(f.v, 7, 3000, 12000, 1000, 20000)
            .unwrap();
    assert_eq!(
        clips_on(&f.tl, f.v),
        vec![
            (1, 0, 3000, 0),
            (7, 3000, 12000, 1000),
            (3, 15000, 3000, 5000),
        ]
    );
    assert!(!f.tl.state().clips.contains_key(&f.b));
    assert_eq!(span(&f.tl, f.a), (0, 3000, 0));
    assert_eq!(span(&f.tl, f.c), (15000, 3000, 5000));
    assert_eq!(span(&f.tl, n), (3000, 12000, 1000));
    assert_eq!(f.tl.total_duration_ticks(), 18000);
    assert_clean(&f.tl);
    assert_undo_redo(&mut f.tl, &before);
}

#[test]
fn overwrite_inside_one_clip_splits_it() {
    let mut f = fixture();
    f.tl.overwrite_edit(f.v, 7, 7000, 2000, 0, 2000).unwrap();
    assert_eq!(
        clips_on(&f.tl, f.v),
        vec![
            (1, 0, 6000, 0),
            (2, 6000, 1000, 4000),
            (7, 7000, 2000, 0),
            (2, 9000, 3000, 7000),
            (3, 12000, 6000, 2000),
        ]
    );
    assert_clean(&f.tl);
}

#[test]
fn overwrite_exactly_over_a_clip_replaces_it_and_into_a_gap_adds() {
    let mut f = fixture();
    f.tl.set_dissolve(f.c, 1).unwrap();
    let n = f.tl.overwrite_edit(f.v, 7, 3 * F, 3 * F, 0, 3 * F).unwrap();
    assert!(!f.tl.state().clips.contains_key(&f.b));
    assert_eq!(span(&f.tl, n), (3 * F, 3 * F, 0));
    // C's outgoing clip changed and has no handle: its dissolve is dropped.
    assert_eq!(f.tl.transition(f.c), None);
    let m = f.tl.overwrite_edit(f.v, 8, 20 * F, F, 0, F).unwrap();
    assert_eq!(span(&f.tl, m), (20 * F, F, 0));
    assert_eq!(f.tl.state().clips.len(), 4);
    assert_clean(&f.tl);
}

#[test]
fn overwrite_respects_max_clips_and_rejects_bad_ranges() {
    let mut tl = NleTimeline::new(60000, 30, 1, 3);
    let v = tl.add_track("V1").unwrap();
    tl.add_clip(v, 1, 0, 3 * F, 0, 10 * F).unwrap();
    tl.add_clip(v, 2, 3 * F, 3 * F, 0, 10 * F).unwrap();
    // Splitting the first clip needs two new clips.
    assert_rejected(&mut tl, &EditError::ClipLimitExceeded, |tl| {
        tl.overwrite_edit(v, 3, F, F, 0, F)
    });
    // Replacing the second clip exactly keeps the count at two.
    tl.overwrite_edit(v, 3, 3 * F, 3 * F, 0, 3 * F).unwrap();
    assert_eq!(tl.state().clips.len(), 2);
    let err = EditError::InvalidRange("timeline overflow");
    assert_rejected(&mut tl, &err, |tl| {
        tl.overwrite_edit(v, 3, u64::MAX, 1, 0, 1)
    });
    let err = EditError::InvalidRange("exceeds source media length");
    assert_rejected(&mut tl, &err, |tl| tl.overwrite_edit(v, 3, 0, 5, 0, 4));
}

// ---------------------------------------------------------------- integrity

#[test]
fn fresh_and_populated_timelines_have_clean_integrity() {
    let tl = NleTimeline::new(60000, 30, 4, 8);
    assert!(tl.check_integrity().is_clean());
    assert!(tl.check_integrity().issues.is_empty());
    let mut f = fixture();
    f.tl.set_dissolve(f.b, 1).unwrap();
    assert_clean(&f.tl);
}

#[test]
fn every_edit_followed_by_undo_restores_the_original_state() {
    type Edit = fn(&mut Fixture) -> Result<(), EditError>;
    let edits: [Edit; 6] = [
        |f| f.tl.slip_edit(f.a, 1000),
        |f| f.tl.slide_edit(f.b, F as i64),
        |f| f.tl.ripple_delete(f.a),
        |f| f.tl.lift(f.c),
        |f| f.tl.insert_edit(f.v, 9, 4500, F, 0, F).map(drop),
        |f| f.tl.overwrite_edit(f.v, 9, 4500, 9000, 0, 9000).map(drop),
    ];
    for edit in edits {
        let mut f = fixture();
        f.tl.set_dissolve(f.c, 1).unwrap();
        let original = f.tl.state().clone();
        edit(&mut f).unwrap();
        assert_ne!(f.tl.state(), &original);
        assert_clean(&f.tl);
        assert_undo_redo(&mut f.tl, &original);
        f.tl.undo().unwrap();
        assert_eq!(f.tl.state(), &original);
    }
}

// ---------------------------------------------------------------- property loop

/// xorshift64*: deterministic, dependency-free.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// Mostly whole frames, sometimes an odd tick count.
    fn ticks(&mut self, max_frames: u64) -> u64 {
        if self.below(5) == 0 {
            self.below(max_frames * F) + 1
        } else {
            (self.below(max_frames) + 1) * F
        }
    }

    fn delta(&mut self, max_frames: u64) -> i64 {
        let t = self.ticks(max_frames) as i64;
        if self.below(2) == 0 { t } else { -t }
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> Option<T> {
        if items.is_empty() {
            None
        } else {
            Some(items[self.below(items.len() as u64) as usize])
        }
    }
}

#[test]
fn seeded_random_edits_keep_integrity_and_undo_redo_exact() {
    for seed in [0x9E37_79B9_7F4A_7C15_u64, 0xD1B5_4A32_D192_ED03] {
        let mut rng = Rng(seed);
        let mut tl = NleTimeline::new(60000, 30, 2, 24);
        let v1 = tl.add_track("V1").unwrap();
        let v2 = tl.add_track("V2").unwrap();
        tl.add_clip(v1, 1, 0, 4 * F, 0, 40 * F).unwrap();
        tl.add_clip(v1, 2, 4 * F, 4 * F, 4 * F, 40 * F).unwrap();
        tl.add_clip(v2, 3, 2 * F, 6 * F, 2 * F, 40 * F).unwrap();
        let tracks = [v1, v2];
        let mut applied = 0;
        for _ in 0..200 {
            let ids: Vec<ClipId> = tl.state().clips.keys().copied().collect();
            let before = tl.clone();
            let op = rng.below(9);
            let result: Result<(), EditError> = match op {
                0 => match rng.pick(&ids) {
                    Some(id) => tl.slip_edit(id, rng.delta(6)),
                    None => continue,
                },
                1 => match rng.pick(&ids) {
                    Some(id) => tl.slide_edit(id, rng.delta(3)),
                    None => continue,
                },
                2 => match rng.pick(&ids) {
                    Some(id) => tl.ripple_delete(id),
                    None => continue,
                },
                3 => match rng.pick(&ids) {
                    Some(id) => tl.lift(id),
                    None => continue,
                },
                4 | 5 => {
                    let track = rng.pick(&tracks).unwrap();
                    let at = rng.below(30) * F + if rng.below(4) == 0 { 700 } else { 0 };
                    let dur = rng.ticks(4);
                    let total = dur + rng.below(8) * F;
                    let src_in = rng.below(total - dur + 1);
                    let asset = 10 + rng.below(20) as u32;
                    if op == 4 {
                        tl.insert_edit(track, asset, at, dur, src_in, total)
                            .map(drop)
                    } else {
                        tl.overwrite_edit(track, asset, at, dur, src_in, total)
                            .map(drop)
                    }
                }
                6 => match rng.pick(&ids) {
                    Some(id) => tl.set_dissolve(id, 1 + rng.below(2) as u32),
                    None => continue,
                },
                7 => match rng.pick(&ids) {
                    Some(id) => {
                        let c = clip(&tl, id);
                        tl.razor_split(id, c.start_tick + rng.below(c.duration_ticks))
                            .map(drop)
                    }
                    None => continue,
                },
                _ => match rng.pick(&ids) {
                    Some(id) => tl.ripple_trim_end(id, rng.delta(2)),
                    None => continue,
                },
            };
            match result {
                Ok(()) => {
                    applied += 1;
                    assert_clean(&tl);
                    let after = tl.state().clone();
                    tl.undo().unwrap();
                    assert_eq!(tl.state(), before.state(), "op {op} undo");
                    tl.redo().unwrap();
                    assert_eq!(tl.state(), &after, "op {op} redo");
                }
                Err(_) => assert_eq!(tl, before, "rejected op {op} changed the timeline"),
            }
        }
        assert!(
            applied >= 60,
            "seed {seed:#x}: only {applied} edits applied"
        );
        assert_clean(&tl);
    }
}
