use nle::{NleTimeline, ResolutionTier, TrackKind};

#[test]
fn video_roles_survive_undo_and_ambiguous_labels() {
    let mut tl = NleTimeline::new(60000, 30, 4, 8);
    let video = tl.add_track_kind("A1", TrackKind::Video).unwrap();
    let sound = tl.add_track_kind("V2", TrackKind::Audio).unwrap();
    tl.undo().unwrap();
    assert_eq!(tl.state().track_kind(sound), None);
    tl.redo().unwrap();
    assert_eq!(tl.state().track_kind(sound), Some(TrackKind::Audio));
    let clip = tl.add_clip(video, 3, 0, 6000, 0, 6000).unwrap();
    tl.add_clip(sound, 100, 0, 4000, 0, 6000).unwrap();
    let cue = tl.add_clip(sound, 200, 4000, 2000, 0, 2000).unwrap();
    assert!(tl.set_dissolve(cue, 1).is_err());
    assert_eq!(
        tl.resolve_at_tick(4500, ResolutionTier::Proxy720p, 96, 64, 48, 32)
            .unwrap()
            .clip_id,
        clip
    );
}

#[test]
fn dissolves_require_cut_alignment_and_source_handles_after_every_edit() {
    let mut tl = NleTimeline::new(60000, 30, 4, 8);
    let video = tl.add_track("V1").unwrap();
    let a = tl.add_clip(video, 2, 0, 8000, 4000, 18000).unwrap();
    let b = tl.add_clip(video, 3, 8000, 12000, 2000, 20000).unwrap();
    let sample = |tl: &NleTimeline, t| {
        tl.resolve_mix_at_tick(t, ResolutionTier::Full4K, (96, 64), (48, 32))
            .unwrap()
    };
    assert!(tl.set_dissolve(a, 1).is_err());
    assert!(tl.set_dissolve(b, 4).is_err());
    assert!(sample(&tl, 8000).outgoing.is_none());
    tl.set_dissolve(b, 3).unwrap();
    let snap = tl.clone();
    assert!(tl.razor_split(b, 12000).is_err());
    assert!(tl.ripple_trim_end(a, 2000).is_err());
    assert!(tl.roll_edit(a, b, 2000).is_err());
    assert!(tl.ripple_trim_end(a, -1).is_err());
    assert_eq!(tl, snap);
    let (_, handle) = tl.razor_split(a, 4000).unwrap();
    assert!(sample(&tl, 7999).outgoing.is_none());
    for (tick, j) in [(8000, 0), (9999, 0), (10000, 1), (13999, 2)] {
        let mix = sample(&tl, tick);
        let outgoing = mix.outgoing.unwrap();
        assert_eq!((outgoing.clip_id, outgoing.source_frame), (handle, 6 + j));
        assert_eq!(
            (mix.incoming.clip_id, mix.incoming.source_frame),
            (b, 1 + j)
        );
        assert_eq!(mix.incoming_weight, (1 + j) as f64 / 4.);
    }
    assert!(sample(&tl, 14000).outgoing.is_none());
    tl.set_dissolve(b, 0).unwrap();
    assert_eq!(sample(&tl, 8000).incoming_weight, 1.);
    tl.undo().unwrap();
    assert_eq!(sample(&tl, 8000).incoming_weight, 0.25);
    tl.redo().unwrap();
    assert!(sample(&tl, 8000).outgoing.is_none());
}

#[test]
fn index_probe_handles_partial_frame_and_respects_configured_duration() {
    let cfg = nle::NleConfig::load_from_crate_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
        .unwrap();
    let mut tl = NleTimeline::new(60000, 30, 1, 3);
    let v = tl.add_track("V1").unwrap();
    tl.add_clip(v, 7, 0, 2001, 0, 2001).unwrap();
    let result = |edit: &NleTimeline| {
        nle::execute_render_queue(edit, &cfg, ResolutionTier::Full4K, Some(u64::MAX), 0)
    };
    assert_eq!(result(&tl).unwrap().frames_rendered, 2);
    tl.add_clip(v, 8, u64::MAX - 2000, 2000, 0, 2000).unwrap();
    assert_eq!(result(&tl), Err(nle::RenderError::DurationLimit));
}
