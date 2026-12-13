use nle::{NleConfig, NleTimeline, ResolutionTier, execute_render_queue};
use std::path::Path;

#[test]
fn audio_above_two_video_tracks_cannot_replace_the_picture() {
    let mut edit = NleTimeline::new(60000, 30, 4, 8);
    let v1 = edit.add_track("V1").unwrap();
    let v2 = edit.add_track("V2").unwrap();
    let a = edit.add_track("A1").unwrap();
    edit.add_clip(v1, 10, 0, 12000, 2000, 14000).unwrap();
    edit.add_clip(v2, 20, 4000, 4000, 8000, 12000).unwrap();
    edit.add_clip(a, 200, 0, 14000, 0, 14000).unwrap();
    let at = |t| {
        edit.resolve_at_tick(t, ResolutionTier::Full4K, 64, 64, 32, 32)
            .map(|s| (s.asset_id, s.source_frame))
    };
    assert_eq!(at(3999), Some((10, 2)));
    assert_eq!(at(4000), Some((20, 4)));
    assert_eq!(at(7999), Some((20, 5)));
    assert_eq!(at(8000), Some((10, 5)));
    assert_eq!(at(12000), None);
}

#[test]
fn invalid_clocks_cannot_panic_or_render_mislabeled_frames() {
    let mut cfg = NleConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    for (clock, fps) in [(60000, 0), (0, 30), (59999, 30), (1, 30)] {
        let mut edit = NleTimeline::new(clock, fps, 2, 4);
        let track = edit.add_track("V1").unwrap();
        edit.add_clip(track, 1, 0, 8000, 0, 8000).unwrap();
        assert!(
            edit.resolve_at_tick(0, ResolutionTier::Full4K, 64, 64, 32, 32)
                .is_none()
        );
        assert!(execute_render_queue(&edit, &cfg, ResolutionTier::Full4K, None, 0).is_err());
    }
    let mut edit = NleTimeline::new(60000, 30, 2, 4);
    let track = edit.add_track("V1").unwrap();
    edit.add_clip(track, 1, 0, 8000, 0, 8000).unwrap();
    for fps in [24, 0] {
        cfg.fps = fps;
        assert!(execute_render_queue(&edit, &cfg, ResolutionTier::Full4K, None, 0).is_err());
    }
}

#[test]
fn source_and_downstream_tick_overflows_are_atomic() {
    let mut edit = NleTimeline::new(60000, 30, 1, 4);
    let v = edit.add_track("V1").unwrap();
    let a = edit
        .add_clip(v, 1, 0, 2000, u64::MAX - 2000, u64::MAX)
        .unwrap();
    let b = edit.add_clip(v, 2, 2000, 2000, 0, 10000).unwrap();
    edit.add_clip(v, 3, u64::MAX - 1000, 1000, 0, 2000).unwrap();
    let initial = edit.clone();
    assert!(edit.ripple_trim_end(a, 1).is_err());
    assert_eq!(edit, initial);
    assert!(edit.roll_edit(a, b, 1).is_err());
    assert_eq!(edit, initial);
    assert!(edit.ripple_trim_end(b, 1).is_err());
    assert_eq!(edit, initial);
}
