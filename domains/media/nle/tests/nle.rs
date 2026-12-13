use std::path::PathBuf;

use nle::{
    execute_render_queue, ConfigError, EditError, NleConfig, NleTimeline, RenderError,
    ResolutionTier,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn nle_inventory_and_rejections() {
    let cfg = NleConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(cfg.ticks_per_sec, 60000);
    assert_eq!(cfg.fps, 30);
    assert_eq!(cfg.duration_sec, 600);
    assert_eq!(NleConfig::parse_toml_str("bad"), Err(ConfigError::MalformedLine(1)));
    assert!(matches!(
        NleConfig::parse_toml_str("nle316_max_config_bytes = 65536\nnle316_ticks_per_sec = 100\nnle316_fps = 30\n"),
        Err(ConfigError::InvalidValue("nle316_ticks_per_sec"))
    ));
}

#[test]
fn nle_multitrack_trim_roll_undo() {
    let cfg = NleConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut tl = NleTimeline::new(cfg.ticks_per_sec, cfg.fps, cfg.max_tracks, cfg.max_clips);
    let v1 = tl.add_track("V1").unwrap();
    let a1 = tl.add_track("A1").unwrap();

    let c1 = tl.add_clip(v1, 10, 0, 120_000, 10_000, 300_000).unwrap();
    let c2 = tl.add_clip(v1, 11, 120_000, 120_000, 20_000, 300_000).unwrap();
    let _aud = tl.add_clip(a1, 101, 0, 240_000, 0, 300_000).unwrap();

    // Ripple trim c1 by +30,000 ticks -> c2 shifts to start at 150,000
    tl.ripple_trim_end(c1, 30_000).unwrap();
    assert_eq!(tl.state().clips[&c1].duration_ticks, 150_000);
    assert_eq!(tl.state().clips[&c2].start_tick, 150_000);

    // Roll edit cut point back by -15,000 ticks
    tl.roll_edit(c1, c2, -15_000).unwrap();
    assert_eq!(tl.state().clips[&c1].duration_ticks, 135_000);
    assert_eq!(tl.state().clips[&c2].start_tick, 135_000);
    assert_eq!(tl.state().clips[&c2].duration_ticks, 135_000);

    // Razor split c2 at 180,000
    let snap_before_split = tl.state().clone();
    let (_, c3) = tl.razor_split(c2, 180_000).unwrap();
    assert_eq!(tl.state().clips[&c2].duration_ticks, 45_000);
    assert_eq!(tl.state().clips[&c3].start_tick, 180_000);

    // Undo / Redo restores exact snapshot
    tl.undo().unwrap();
    assert_eq!(*tl.state(), snap_before_split);
    tl.redo().unwrap();
    assert!(tl.state().clips.contains_key(&c3));
}

#[test]
fn nle_proxy_frame_mapping() {
    let cfg = NleConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut tl = NleTimeline::new(cfg.ticks_per_sec, cfg.fps, cfg.max_tracks, cfg.max_clips);
    let v1 = tl.add_track("V1").unwrap();
    tl.add_clip(v1, 77, 60_000, 180_000, 120_000, 500_000).unwrap();

    for frame in [30_u64, 45, 90, 119] {
        let tick = frame * (cfg.ticks_per_sec / cfg.fps);
        let full = tl.resolve_at_tick(tick, ResolutionTier::Full4K, cfg.width_4k, cfg.height_4k, cfg.width_proxy, cfg.height_proxy).unwrap();
        let proxy = tl.resolve_at_tick(tick, ResolutionTier::Proxy720p, cfg.width_4k, cfg.height_4k, cfg.width_proxy, cfg.height_proxy).unwrap();
        assert_eq!(full.source_tick, proxy.source_tick);
        assert_eq!(full.source_frame, proxy.source_frame);
        assert_eq!((full.width, full.height), (3840, 2160));
        assert_eq!((proxy.width, proxy.height), (1280, 720));
    }
}

#[test]
fn nle_index_probe_hashes_18000_descriptors() {
    let cfg = NleConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut tl = NleTimeline::new(cfg.ticks_per_sec, cfg.fps, cfg.max_tracks, cfg.max_clips);
    let v1 = tl.add_track("V1").unwrap();
    let v2 = tl.add_track("V2").unwrap();
    // Construct full 10-minute (600s * 60000 ticks = 36,000,000 ticks -> 18,000 frames @ 30fps) timeline
    let chunk = 3_600_000_u64;
    for i in 0..10_u64 {
        tl.add_clip(v1, (i + 1) as u32, i * chunk, chunk, 0, chunk * 2).unwrap();
    }
    tl.add_clip(v2, 99, 600_000, 1_200_000, 0, 2_000_000).unwrap();

    let r1 = execute_render_queue(&tl, &cfg, ResolutionTier::Full4K, None, 0).unwrap();
    let r2 = execute_render_queue(&tl, &cfg, ResolutionTier::Full4K, None, 0).unwrap();
    assert_eq!(r1.frames_rendered, 18_000);
    assert_eq!(r1.dropped_frames, 0);
    assert_eq!(r1.manifest_hash, r2.manifest_hash);
}

#[test]
fn nle_negative_controls_reject_overlap_and_drops() {
    let cfg = NleConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut tl = NleTimeline::new(cfg.ticks_per_sec, cfg.fps, cfg.max_tracks, cfg.max_clips);
    let v1 = tl.add_track("V1").unwrap();
    tl.add_clip(v1, 1, 0, 60_000, 0, 120_000).unwrap();

    let before = tl.state().clone();
    assert_eq!(
        tl.add_clip(v1, 2, 30_000, 60_000, 0, 120_000),
        Err(EditError::OverlapDetected)
    );
    assert_eq!(*tl.state(), before);

    assert!(matches!(
        execute_render_queue(&tl, &cfg, ResolutionTier::Full4K, Some(10), 50),
        Err(RenderError::FramesDropped { dropped, .. }) if dropped > 0
    ));
}
