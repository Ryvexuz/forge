use std::fs;
use std::path::PathBuf;

use nle::{execute_render_queue, NleConfig, NleTimeline, ResolutionTier};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = NleConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let mut tl = NleTimeline::new(cfg.ticks_per_sec, cfg.fps, cfg.max_tracks, cfg.max_clips);
    let v1 = tl.add_track("V1").unwrap();
    let a1 = tl.add_track("A1").unwrap();
    let chunk = 3_600_000_u64; // 60s
    for i in 0..10_u64 {
        tl.add_clip(v1, (i + 1) as u32, i * chunk, chunk, 0, chunk * 2).unwrap();
    }
    tl.add_clip(a1, 200, 0, 10 * chunk, 0, 10 * chunk).unwrap();

    let report = execute_render_queue(&tl, &cfg, ResolutionTier::Full4K, None, 0).expect("probe index lookups");
    let out_dir = crate_dir.ancestors().nth(5).unwrap().join("scratch").join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).expect("mkdir scratch");
    fs::write(
        out_dir.join("render_manifest.txt"),
        format!(
            "run_id={}\nframes={}\ndropped={}\nmax_frame_us={}\nhash={:016x}\n",
            cfg.run_id, report.frames_rendered, report.dropped_frames, report.max_frame_us, report.manifest_hash
        ),
    )
    .expect("write manifest");

    println!(
        "nle_check: ok index_only frames={} dropped={} max_frame_us={} manifest_hash={:016x}",
        report.frames_rendered, report.dropped_frames, report.max_frame_us, report.manifest_hash
    );
}
