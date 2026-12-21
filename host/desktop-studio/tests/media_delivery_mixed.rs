//! IW4-J: Mixed multi-track audio + 4K streaming delivery orchestration tests.
//!
//! Until IW4-wire declares `host/desktop-studio/src/media_delivery/mod.rs`,
//! this integration test compiles `audio_mixdown`, `movie_sink`, `render_4k`,
//! and `deliver` as sibling modules so `deliver.rs` uses `super::*` identically
//! both here and once wired into `desktop_studio::media_delivery`.

#[allow(dead_code)]
#[path = "../src/media_delivery/audio_mixdown.rs"]
mod audio_mixdown;
#[allow(dead_code)]
#[path = "../src/media_delivery/movie_sink.rs"]
mod movie_sink;
#[allow(dead_code)]
#[path = "../src/media_delivery/render_4k.rs"]
mod render_4k;
#[path = "../src/media_delivery/deliver.rs"]
mod deliver;

use audio_mixdown::{
    MixdownClipSpec, MixdownSpec, MixdownTrackSpec, VideoRate, aligned_sample_count,
};
use deliver::{
    DEFAULT_AV_DURATION_TOLERANCE_SECS, DELIVERY_MANIFEST_SCHEMA_VERSION, DeliveryConfig,
    DeliveryError, DeliveryJob, DeliveryManifest, DeliveryPhase, DeliveryProgress,
    DeliveryProgressWeights, deliver_video, parse_ffprobe_json, probe_movie,
    resolve_ffprobe_for_ffmpeg, sha256_file, validate_output_path, verify_probe_av_sync,
    write_manifest_atomic,
};
use foundation::sha256::sha256_hex;
use mediaio::{limits::DecodeLimits, wav::decode_wav};
use movie_sink::MovieAudioCodec;
use nle::{Fade, FadeCurve, FrameSource, NleTimeline, StereoF32, TrackKind};
use render_4k::{Render4kConfig, Render4kJob, UHD_4K, UHD_FRAME_BYTES};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

const FPS: u64 = 24;
/// 48 kHz * 25: 50_000 ticks/frame, 25 ticks/sample.
const TPS: u64 = 1_200_000;
const STEP: u64 = TPS / FPS;
const RATE: u32 = 48_000;

/// Fresh temporary directory rooted at a canonicalized temp dir (avoiding any
/// symlinked temp ancestor traps across platforms), cleaned up on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = base.join(format!("forge-iw4j-{tag}-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn entries(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn require_staged_ffmpeg_and_ffprobe() -> (PathBuf, PathBuf) {
    let ffmpeg = desktop_studio::resolve_studio_ffmpeg()
        .expect("staged LGPL ffmpeg is required for mixed media delivery tests");
    let ffprobe = resolve_ffprobe_for_ffmpeg(&ffmpeg)
        .expect("staged ffprobe is required beside staged ffmpeg");
    (ffmpeg, ffprobe)
}

/// Synthetic UHD frame generator with distinct pictures per frame so every
/// frame exercises cache eviction under a 2-frame budget.
struct SyntheticUhd {
    frames: BTreeMap<u32, u64>,
    decodes: u64,
    largest_bytes: usize,
}

impl FrameSource for SyntheticUhd {
    fn frame_count(&self, asset_id: u32) -> Option<u64> {
        self.frames.get(&asset_id).copied()
    }

    fn decode(&mut self, asset: u32, frame: u64, w: u32, h: u32) -> Result<Vec<u8>, String> {
        self.decodes += 1;
        let base = [
            (32 + (frame * 11) % 190) as u8,
            ((asset * 67) % 256) as u8,
            (210 - (frame * 5) % 160) as u8,
            255,
        ];
        let bar = (frame as usize * 72) % w as usize;
        let mut row = base.repeat(w as usize);
        for px in row.as_chunks_mut::<4>().0.iter_mut().skip(bar).take(64) {
            px.copy_from_slice(&[245, 245, 245, 255]);
        }
        let picture = row.repeat(h as usize);
        self.largest_bytes = self.largest_bytes.max(picture.len());
        Ok(picture)
    }
}

fn sine_stereo(len: usize, sample_rate: u32, hz: f32, amp: f32) -> Arc<[StereoF32]> {
    Arc::from(
        (0..len)
            .map(|i| {
                let s = (std::f32::consts::TAU * hz * i as f32 / sample_rate as f32).sin() * amp;
                [s, s]
            })
            .collect::<Vec<_>>(),
    )
}

fn constant_stereo(len: usize, left: f32, right: f32) -> Arc<[StereoF32]> {
    Arc::from(vec![[left, right]; len])
}

/// Build a 48-frame (2.0 s @ 24 fps) 2-shot timeline, synthetic UHD source, and
/// 3-track multi-clip [`MixdownSpec`] (bed with gain, lead tone with fades, muted track).
fn build_fixture(sample_rate: u32) -> (NleTimeline, SyntheticUhd, MixdownSpec) {
    let mut tl = NleTimeline::new(TPS, FPS, 4, 8);
    let v1 = tl.add_track("V1").unwrap();
    let a1 = tl.add_track_kind("A1", TrackKind::Audio).unwrap();
    tl.add_clip(v1, 1, 0, 24 * STEP, 0, 24 * STEP).unwrap();
    tl.add_clip(v1, 2, 24 * STEP, 24 * STEP, 0, 24 * STEP)
        .unwrap();
    tl.add_clip(a1, 100, 0, 48 * STEP, 0, 48 * STEP).unwrap();

    let source = SyntheticUhd {
        frames: BTreeMap::from([(1, 24), (2, 24)]),
        decodes: 0,
        largest_bytes: 0,
    };

    let fps = VideoRate::FPS_24;
    let total_samples = aligned_sample_count(48, sample_rate, fps).unwrap() as usize;
    let half_samples = aligned_sample_count(24, sample_rate, fps).unwrap() as usize;
    let second_half = total_samples - half_samples;

    let mut mixdown = MixdownSpec::new(sample_rate, fps, 48);
    mixdown.block_frames = 4_096;
    mixdown.tracks = vec![
        MixdownTrackSpec::new("BED").with_gain_db(-6.0),
        MixdownTrackSpec::new("LEAD").with_gain_db(0.0),
        MixdownTrackSpec::new("MUTED_SCRATCH").with_mute(true),
    ];
    mixdown.clips = vec![
        MixdownClipSpec::from_video_frames(
            "bed_full",
            0,
            0,
            48,
            sine_stereo(total_samples, sample_rate, 220.0, 0.25),
        ),
        MixdownClipSpec::from_video_frames(
            "lead_part1",
            1,
            0,
            24,
            sine_stereo(half_samples, sample_rate, 440.0, 0.35),
        )
        .with_fades(Fade::new(1_000, FadeCurve::Linear), Fade::NONE),
        MixdownClipSpec::from_video_frames(
            "lead_part2",
            1,
            24,
            24,
            sine_stereo(second_half, sample_rate, 880.0, 0.35),
        )
        .with_fades(Fade::NONE, Fade::new(1_000, FadeCurve::EqualPower)),
        MixdownClipSpec::from_video_frames(
            "muted_clip",
            2,
            0,
            48,
            constant_stereo(total_samples, 0.95, 0.95),
        ),
    ];
    (tl, source, mixdown)
}

#[test]
fn full_mixed_4k_mp4_delivery_verifies_sha256_ffprobe_and_manifest() {
    let (ffmpeg, ffprobe) = require_staged_ffmpeg_and_ffprobe();
    let scratch = Scratch::new("full-mp4");
    let movie_path = scratch.0.join("deliverable_4k.mp4");
    let manifest_path = scratch.0.join("deliverable_4k.manifest.json");
    let wav_path = scratch.0.join("deliverable_4k.mix.wav");

    let (tl, source, mixdown) = build_fixture(RATE);
    let config = DeliveryConfig::uhd_4k(&movie_path, 24)
        .with_render(
            Render4kConfig::new(24)
                .with_cache_frames(2)
                .with_progress_chunk(8),
        )
        .with_video_bitrate_kbps(40_000)
        .with_manifest_path(&manifest_path)
        .with_sidecar_wav_path(&wav_path)
        .with_ffmpeg_path(&ffmpeg)
        .with_ffprobe_path(&ffprobe);

    let job = DeliveryJob::new(config.clone()).unwrap();
    assert_eq!(job.config().render.fps, 24);
    let render_job = Render4kJob::new(config.render.clone()).unwrap();
    let mut preview = render_job.preview(source).unwrap();

    let mut updates: Vec<DeliveryProgress> = Vec::new();
    let mut saw_prepublish_clean = true;
    let report = job
        .deliver_with_preview(&tl, &mut preview, &mixdown, &mut |p| {
            // Until the final VerifyManifest 100% callback, no final deliverable
            // should be published at the destination paths.
            if !(p.phase == DeliveryPhase::VerifyManifest && p.phase_fraction >= 1.0)
                && (movie_path.exists() || manifest_path.exists() || wav_path.exists())
            {
                saw_prepublish_clean = false;
            }
            updates.push(*p);
        })
        .unwrap();

    assert!(saw_prepublish_clean, "outputs must only publish atomically after verification");
    assert_eq!(report.progress_reports as usize, updates.len());
    assert!(updates.len() >= 10);

    // Phases appear in monotonic order and cover all four phases.
    let phase_rank = |p: DeliveryPhase| match p {
        DeliveryPhase::AudioMixdown => 0,
        DeliveryPhase::VideoRender => 1,
        DeliveryPhase::MuxPublish => 2,
        DeliveryPhase::VerifyManifest => 3,
    };
    for pair in updates.windows(2) {
        assert!(
            phase_rank(pair[1].phase) >= phase_rank(pair[0].phase),
            "phase regressed: {:?} -> {:?}",
            pair[0].phase,
            pair[1].phase
        );
        assert!(
            pair[1].overall_percent >= pair[0].overall_percent - 1e-4,
            "overall_percent regressed: {} -> {}",
            pair[0].overall_percent,
            pair[1].overall_percent
        );
        assert!(pair[1].elapsed_ms >= pair[0].elapsed_ms);
    }
    assert!(updates.iter().any(|u| u.phase == DeliveryPhase::AudioMixdown));
    assert!(updates.iter().any(|u| u.phase == DeliveryPhase::VideoRender));
    assert!(updates.iter().any(|u| u.phase == DeliveryPhase::MuxPublish));
    assert!(updates.iter().any(|u| u.phase == DeliveryPhase::VerifyManifest));
    let last = updates.last().unwrap();
    assert_eq!(last.phase, DeliveryPhase::VerifyManifest);
    assert_eq!(last.overall_percent, 100.0);
    assert_eq!(last.frames_rendered, 48);
    assert_eq!(last.total_frames, 48);
    assert_eq!(last.audio_samples_mixed, 96_000);
    assert_eq!(last.total_audio_samples, 96_000);
    assert_eq!(last.bytes_written, report.movie.bytes);

    // Bounded memory: 48 unique UHD frames rendered through a 2-frame cache.
    let r = report.render.render;
    assert_eq!((r.width, r.height), UHD_4K);
    assert_eq!(r.frames, 48);
    assert!(r.peak_cache_bytes <= 2 * UHD_FRAME_BYTES);
    assert!(r.cache_evictions >= 46);
    assert_eq!(preview.source_mut().decodes, 48);
    assert_eq!(preview.source_mut().largest_bytes, UHD_FRAME_BYTES);

    // Only the three published files exist; zero staging files left behind.
    assert_eq!(report.output_path, movie_path);
    assert_eq!(report.manifest_path.as_deref(), Some(manifest_path.as_path()));
    assert_eq!(report.sidecar_wav_path.as_deref(), Some(wav_path.as_path()));
    assert_eq!(
        report.probe.video.as_ref().map(|v| v.codec_name.as_str()),
        Some("h264")
    );
    assert_eq!(
        report.probe.audio.as_ref().map(|a| a.codec_name.as_str()),
        Some("aac")
    );
    assert_eq!(
        scratch.entries(),
        [
            "deliverable_4k.manifest.json",
            "deliverable_4k.mix.wav",
            "deliverable_4k.mp4"
        ]
    );

    // Independent SHA-256 verification of both movie and sidecar WAV.
    let movie_bytes = fs::read(&movie_path).unwrap();
    assert_eq!(movie_bytes.len() as u64, report.movie.bytes);
    assert_eq!(report.manifest.file_bytes, report.movie.bytes);
    assert_eq!(report.manifest.sha256_hex, sha256_hex(&movie_bytes));
    let (stream_len, stream_sha) = sha256_file(&movie_path).unwrap();
    assert_eq!((stream_len, stream_sha), (report.movie.bytes, report.manifest.sha256_hex.clone()));

    let wav_bytes = fs::read(&wav_path).unwrap();
    assert_eq!(
        report.manifest.sidecar_wav_sha256_hex.as_deref(),
        Some(sha256_hex(&wav_bytes).as_str())
    );
    let decoded_wav = decode_wav(&wav_bytes, &DecodeLimits::standard_4k()).unwrap();
    assert_eq!(decoded_wav.sample_rate, RATE);
    assert_eq!(decoded_wav.channels, 2);
    assert_eq!(decoded_wav.data.len(), 96_000 * 4);

    // Audio mixdown stats & BS.1770 loudness.
    assert!(report.av_sync.is_locked());
    assert!(report.audio_stats.is_clean());
    assert!(report.audio_stats.integrated_lufs.is_some());
    assert_eq!(report.manifest.audio_overs, 0);
    assert!(report.manifest.audio_peak_amplitude > 0.3 && report.manifest.audio_peak_amplitude < 0.7);

    // ffprobe A/V metadata & duration equality.
    assert!(report.av_duration_check.passed);
    assert!(
        report.av_duration_check.duration_diff_secs <= DEFAULT_AV_DURATION_TOLERANCE_SECS
    );
    assert!((report.av_duration_check.video_duration_secs - 2.0).abs() <= 0.05);
    assert!((report.av_duration_check.audio_duration_secs - 2.0).abs() <= 0.05);
    assert_eq!(report.manifest.video_codec, "h264");
    assert_eq!((report.manifest.width, report.manifest.height), UHD_4K);
    assert_eq!(report.manifest.fps, 24);
    assert_eq!(report.manifest.frame_count, 48);
    assert_eq!(report.manifest.audio_codec, "aac");
    assert_eq!(report.manifest.audio_sample_rate, RATE);
    assert_eq!(report.manifest.audio_channels, 2);
    assert_eq!(report.manifest.audio_sample_count, 96_000);
    assert!(report.manifest.av_duration_equal);
    assert!(report.manifest.av_sync_locked);
    assert_eq!(report.manifest.schema_version, DELIVERY_MANIFEST_SCHEMA_VERSION);

    // JSON manifest on disk parses back cleanly and matches the in-memory report.
    let manifest_text = fs::read_to_string(&manifest_path).unwrap();
    let parsed = DeliveryManifest::from_json_str(&manifest_text).unwrap();
    assert_eq!(parsed.schema_version, report.manifest.schema_version);
    assert_eq!(parsed.output_path, report.manifest.output_path);
    assert_eq!(parsed.sha256_hex, report.manifest.sha256_hex);
    assert_eq!(parsed.video_codec, "h264");
    assert_eq!(parsed.audio_codec, "aac");
    assert_eq!(parsed.frame_count, 48);
    assert_eq!(parsed.audio_sample_rate, RATE);
    assert_eq!(parsed.audio_channels, 2);
    assert!(parsed.av_duration_equal);
    assert!((parsed.video_duration_secs - report.manifest.video_duration_secs).abs() < 1e-6);
    assert!((parsed.audio_duration_secs - report.manifest.audio_duration_secs).abs() < 1e-6);
    assert!(!parsed.to_json_canonical().unwrap().is_empty());

    // Standalone atomic manifest writer also works cleanly.
    let copy_manifest_path = scratch.0.join("manifest_copy.json");
    write_manifest_atomic(&parsed, &copy_manifest_path).unwrap();
    assert_eq!(fs::read_to_string(&copy_manifest_path).unwrap(), manifest_text);

    // Tampered manifests (unknown field, bad schema, bad sha256) fail closed.
    let unknown_field = manifest_text.replacen('{', "{\"unexpected_extra\": 1,", 1);
    assert!(matches!(
        DeliveryManifest::from_json_str(&unknown_field),
        Err(DeliveryError::Verification(_))
    ));
    let bad_schema = manifest_text.replacen("\"schema_version\": 1", "\"schema_version\": 99", 1);
    assert!(matches!(
        DeliveryManifest::from_json_str(&bad_schema),
        Err(DeliveryError::Verification(_))
    ));
    let bad_sha = manifest_text.replacen(&parsed.sha256_hex, "not-a-valid-sha256", 1);
    assert!(matches!(
        DeliveryManifest::from_json_str(&bad_sha),
        Err(DeliveryError::Verification(_))
    ));
}

#[test]
fn pcm16_mov_ranged_delivery_achieves_tight_av_duration_equality() {
    let (ffmpeg, ffprobe) = require_staged_ffmpeg_and_ffprobe();
    let scratch = Scratch::new("pcm-ranged");
    let movie_path = scratch.0.join("trimmed_4k.mov");
    let manifest_path = scratch.0.join("trimmed_4k.json");

    // 44.1 kHz at 24 fps = 1837.5 samples/frame; range 1..13 spans 12 frames = 0.5 s.
    const RATE_44K: u32 = 44_100;
    let (tl, source, mixdown) = build_fixture(RATE_44K);
    let config = DeliveryConfig::uhd_4k(&movie_path, 24)
        .with_manifest_path(&manifest_path)
        .with_cache_frames(2)
        .with_progress_chunk(4)
        .with_range(1..13)
        .with_audio_codec(MovieAudioCodec::Pcm16)
        .with_av_duration_tolerance_secs(0.005)
        .with_ffmpeg_path(&ffmpeg)
        .with_ffprobe_path(&ffprobe);

    let cancel = Arc::new(AtomicBool::new(false));
    let mut last_percent = 0.0f32;
    let report = deliver_video(config, &tl, source, &mixdown, cancel, &mut |p| {
        assert!(p.overall_percent >= last_percent - 1e-4);
        last_percent = p.overall_percent;
    })
    .unwrap();

    assert_eq!(last_percent, 100.0);
    assert_eq!(report.movie.container, "mov");
    assert_eq!(report.movie.frames, 12);
    // floor(13 * 44100 / 24) - floor(1 * 44100 / 24) = 23887 - 1837 = 22050
    assert_eq!(report.movie.audio_samples, 22_050);
    assert_eq!(report.manifest.audio_codec, "pcm_s16le");
    assert_eq!(report.manifest.audio_sample_rate, RATE_44K);
    assert_eq!(report.manifest.audio_channels, 2);
    assert!(report.av_duration_check.duration_diff_secs <= 0.005);
    assert_eq!(
        scratch.entries(),
        ["trimmed_4k.json", "trimmed_4k.mov"]
    );
    let bytes = fs::read(&movie_path).unwrap();
    assert_eq!(report.manifest.sha256_hex, sha256_hex(&bytes));
}

#[test]
fn cancel_mid_mixdown_stops_promptly_and_leaves_previous_deliverable_intact() {
    let (ffmpeg, ffprobe) = require_staged_ffmpeg_and_ffprobe();
    let scratch = Scratch::new("cancel-mix");
    let movie_path = scratch.0.join("final.mp4");
    let manifest_path = scratch.0.join("final.json");
    let wav_path = scratch.0.join("final.wav");

    let sentinel_movie = b"previous-good-4k-movie-bytes".to_vec();
    let sentinel_manifest = b"{\"previous\":true}\n".to_vec();
    fs::write(&movie_path, &sentinel_movie).unwrap();
    fs::write(&manifest_path, &sentinel_manifest).unwrap();

    let (tl, source, mut mixdown) = build_fixture(RATE);
    mixdown.block_frames = 2_048; // ~47 blocks so cancel triggers mid-mixdown.

    let config = DeliveryConfig::uhd_4k(&movie_path, 24)
        .with_manifest_path(&manifest_path)
        .with_sidecar_wav_path(&wav_path)
        .with_cache_frames(2)
        .with_ffmpeg_path(&ffmpeg)
        .with_ffprobe_path(&ffprobe);

    let job = DeliveryJob::new(config.clone()).unwrap();
    let token = job.cancel_token();
    let render_job = Render4kJob::new(config.render.clone()).unwrap();
    let mut preview = render_job.preview(source).unwrap();

    let mut mix_callbacks = 0usize;
    let err = job
        .deliver_with_preview(&tl, &mut preview, &mixdown, &mut |p| {
            if p.phase == DeliveryPhase::AudioMixdown {
                mix_callbacks += 1;
                if mix_callbacks >= 3 {
                    token.store(true, Ordering::Release);
                }
            }
        })
        .unwrap_err();

    assert_eq!(
        err,
        DeliveryError::Cancelled {
            phase: DeliveryPhase::AudioMixdown,
            frames_rendered: 0,
        }
    );
    assert_eq!(preview.source_mut().decodes, 0, "video render must not start");
    assert_eq!(scratch.entries(), ["final.json", "final.mp4"]);
    assert_eq!(fs::read(&movie_path).unwrap(), sentinel_movie);
    assert_eq!(fs::read(&manifest_path).unwrap(), sentinel_manifest);
    assert!(!wav_path.exists());
}

#[test]
fn cancel_mid_render_stops_promptly_and_leaves_no_partial_output() {
    let (ffmpeg, ffprobe) = require_staged_ffmpeg_and_ffprobe();
    let scratch = Scratch::new("cancel-render");
    let movie_path = scratch.0.join("deliverable.mp4");
    let manifest_path = scratch.0.join("deliverable.json");

    let sentinel_movie: Vec<u8> = (0..32 * 1024u32).map(|i| ((i * 29) % 251) as u8).collect();
    let sentinel_manifest = b"{\"sentinel\":1}\n".to_vec();
    fs::write(&movie_path, &sentinel_movie).unwrap();
    fs::write(&manifest_path, &sentinel_manifest).unwrap();

    let (tl, source, mixdown) = build_fixture(RATE);
    let config = DeliveryConfig::uhd_4k(&movie_path, 24)
        .with_manifest_path(&manifest_path)
        .with_cache_frames(2)
        .with_progress_chunk(4)
        .with_ffmpeg_path(&ffmpeg)
        .with_ffprobe_path(&ffprobe);

    let job = DeliveryJob::new(config.clone()).unwrap();
    let token = job.cancel_token();
    let render_job = Render4kJob::new(config.render.clone()).unwrap();
    let mut preview = render_job.preview(source).unwrap();

    let mut render_frames_seen = Vec::new();
    let err = job
        .deliver_with_preview(&tl, &mut preview, &mixdown, &mut |p| {
            if p.phase == DeliveryPhase::VideoRender {
                render_frames_seen.push(p.frames_rendered);
                if p.frames_rendered >= 8 {
                    token.store(true, Ordering::Release);
                }
            }
        })
        .unwrap_err();

    assert_eq!(
        err,
        DeliveryError::Cancelled {
            phase: DeliveryPhase::VideoRender,
            frames_rendered: 8,
        }
    );
    assert_eq!(render_frames_seen, [4, 8]);
    assert!(
        preview.source_mut().decodes <= 9,
        "stopped promptly after cancel (decodes={})",
        preview.source_mut().decodes
    );
    assert_eq!(scratch.entries(), ["deliverable.json", "deliverable.mp4"]);
    assert_eq!(fs::read(&movie_path).unwrap(), sentinel_movie);
    assert_eq!(fs::read(&manifest_path).unwrap(), sentinel_manifest);

    // Pre-cancelled token refuses to start and does zero work.
    let (tl2, source2, mixdown2) = build_fixture(RATE);
    let job2 = DeliveryJob::new(config).unwrap();
    job2.cancel();
    assert!(job2.is_cancelled());
    let mut preview2 = render_job.preview(source2).unwrap();
    let err2 = job2
        .deliver_with_preview(&tl2, &mut preview2, &mixdown2, &mut |_| {
            panic!("pre-cancelled job must not emit progress");
        })
        .unwrap_err();
    assert_eq!(
        err2,
        DeliveryError::Cancelled {
            phase: DeliveryPhase::AudioMixdown,
            frames_rendered: 0,
        }
    );
    assert_eq!(preview2.source_mut().decodes, 0);
    assert_eq!(scratch.entries(), ["deliverable.json", "deliverable.mp4"]);
}

#[test]
fn verification_failure_inside_deliver_cleans_staging_and_preserves_existing_output() {
    let (ffmpeg, _ffprobe) = require_staged_ffmpeg_and_ffprobe();
    let scratch = Scratch::new("verify-fail-deliver");
    let movie_path = scratch.0.join("verified.mp4");
    let manifest_path = scratch.0.join("verified.json");
    let wav_path = scratch.0.join("verified.wav");

    let old_movie = b"previous-verified-movie".to_vec();
    let old_manifest = b"{\"verified\":true}\n".to_vec();
    let old_wav = b"previous-verified-wav".to_vec();
    fs::write(&movie_path, &old_movie).unwrap();
    fs::write(&manifest_path, &old_manifest).unwrap();
    fs::write(&wav_path, &old_wav).unwrap();

    // Passing `ffmpeg` in place of `ffprobe` lets mixdown, 4K render, mux, and SHA-256
    // complete into staging files, then fails cleanly during `probe_movie` (cross-platform).
    // Because verification runs on staged outputs before atomic rename, all staging files
    // must be removed and all three existing deliverables must remain byte-identical.
    let (tl, source, mixdown) = build_fixture(RATE);
    let config = DeliveryConfig::uhd_4k(&movie_path, 24)
        .with_manifest_path(&manifest_path)
        .with_sidecar_wav_path(&wav_path)
        .with_cache_frames(2)
        .with_progress_chunk(6)
        .with_range(0..6)
        .with_ffmpeg_path(&ffmpeg)
        .with_ffprobe_path(&ffmpeg);

    let job = DeliveryJob::new(config).unwrap();
    let err = job.deliver(&tl, source, &mixdown, &mut |_| {}).unwrap_err();
    assert!(
        matches!(err, DeliveryError::Verification(_)),
        "expected fail-closed Verification error, got: {err}"
    );
    assert_eq!(
        scratch.entries(),
        ["verified.json", "verified.mp4", "verified.wav"],
        "zero staging files may remain after verification failure"
    );
    assert_eq!(fs::read(&movie_path).unwrap(), old_movie);
    assert_eq!(fs::read(&manifest_path).unwrap(), old_manifest);
    assert_eq!(fs::read(&wav_path).unwrap(), old_wav);
}

fn run_ffmpeg(ffmpeg: &Path, args: &[&str]) {
    let out = Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ffmpeg fixture generation failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn verification_fails_closed_on_missing_streams_and_duration_divergence() {
    // 1. Pure ffprobe JSON parser + verifier checks.
    let valid_json = r#"{
        "format": { "format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "2.000000" },
        "streams": [
            {
                "codec_type": "video",
                "codec_name": "h264",
                "width": 3840,
                "height": 2160,
                "pix_fmt": "yuv420p",
                "nb_frames": "48",
                "duration": "2.000000"
            },
            {
                "codec_type": "audio",
                "codec_name": "aac",
                "sample_rate": "48000",
                "channels": 2,
                "duration": "2.021333"
            }
        ]
    }"#;
    let info = parse_ffprobe_json(valid_json).unwrap();
    let check = verify_probe_av_sync(&info, 3840, 2160, 48, 24, 48_000, 0.05).unwrap();
    assert!(check.passed);
    assert!(check.duration_diff_secs < 0.025);

    // Fallback to duration_ts * time_base when duration == "N/A".
    let fallback_json = r#"{
        "streams": [
            {
                "codec_type": "video",
                "codec_name": "h264",
                "width": 3840,
                "height": 2160,
                "nb_frames": "24",
                "duration": "N/A",
                "duration_ts": 24000,
                "time_base": "1/24000"
            },
            {
                "codec_type": "audio",
                "codec_name": "pcm_s16le",
                "sample_rate": "48000",
                "channels": 2,
                "duration": "N/A",
                "duration_ts": 48000,
                "time_base": "1/48000"
            }
        ]
    }"#;
    let fb_info = parse_ffprobe_json(fallback_json).unwrap();
    let fb_check = verify_probe_av_sync(&fb_info, 3840, 2160, 24, 24, 48_000, 0.001).unwrap();
    assert_eq!(fb_check.duration_diff_secs, 0.0);

    // Missing audio stream fails closed.
    let mut no_audio = info.clone();
    no_audio.audio = None;
    let err = verify_probe_av_sync(&no_audio, 3840, 2160, 48, 24, 48_000, 0.05).unwrap_err();
    assert!(matches!(err, DeliveryError::Verification(_)), "{err}");

    // Missing video stream fails closed.
    let mut no_video = info.clone();
    no_video.video = None;
    let err = verify_probe_av_sync(&no_video, 3840, 2160, 48, 24, 48_000, 0.05).unwrap_err();
    assert!(matches!(err, DeliveryError::Verification(_)), "{err}");

    // Divergent A/V duration fails closed.
    let mut diverged = info.clone();
    diverged.audio.as_mut().unwrap().duration_secs = 2.25;
    let err = verify_probe_av_sync(&diverged, 3840, 2160, 48, 24, 48_000, 0.05).unwrap_err();
    assert!(
        matches!(err, DeliveryError::Verification(ref m) if m.contains("mismatch")),
        "{err}"
    );

    // Wrong resolution / wrong frame count / wrong sample rate / mono all fail closed.
    let mut wrong_res = info.clone();
    wrong_res.video.as_mut().unwrap().width = 1920;
    assert!(verify_probe_av_sync(&wrong_res, 3840, 2160, 48, 24, 48_000, 0.05).is_err());

    let mut wrong_frames = info.clone();
    wrong_frames.video.as_mut().unwrap().frame_count = Some(47);
    assert!(verify_probe_av_sync(&wrong_frames, 3840, 2160, 48, 24, 48_000, 0.05).is_err());

    let mut wrong_rate = info.clone();
    wrong_rate.audio.as_mut().unwrap().sample_rate = 44_100;
    assert!(verify_probe_av_sync(&wrong_rate, 3840, 2160, 48, 24, 48_000, 0.05).is_err());

    let mut mono = info;
    mono.audio.as_mut().unwrap().channels = 1;
    assert!(verify_probe_av_sync(&mono, 3840, 2160, 48, 24, 48_000, 0.05).is_err());

    assert!(parse_ffprobe_json("not json").is_err());
    assert!(parse_ffprobe_json("{}").is_err());

    // 2. Real ffmpeg + real ffprobe fail-closed tests on genuine broken media files.
    let (ffmpeg, ffprobe) = require_staged_ffmpeg_and_ffprobe();
    let scratch = Scratch::new("verify-real");

    // (a) Real video-only MP4 (missing audio stream).
    let video_only = scratch.0.join("video_only.mp4");
    run_ffmpeg(
        &ffmpeg,
        &[
            "-hide_banner",
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=320x180:r=24:d=1",
            "-c:v",
            "libopenh264",
            "-pix_fmt",
            "yuv420p",
            "-an",
            video_only.to_str().unwrap(),
        ],
    );
    let probed_vo = probe_movie(&ffprobe, &video_only).unwrap();
    assert!(probed_vo.video.is_some());
    assert!(probed_vo.audio.is_none());
    let vo_err = verify_probe_av_sync(&probed_vo, 320, 180, 24, 24, 48_000, 0.05).unwrap_err();
    assert!(
        matches!(vo_err, DeliveryError::Verification(ref m) if m.contains("missing an audio stream")),
        "{vo_err}"
    );

    // (b) Real MP4 where video is 1.0 s and audio is 2.0 s (A/V duration divergence).
    let mismatched = scratch.0.join("mismatched_av.mp4");
    run_ffmpeg(
        &ffmpeg,
        &[
            "-hide_banner",
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=320x180:r=24:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
            "-c:v",
            "libopenh264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ac",
            "2",
            mismatched.to_str().unwrap(),
        ],
    );
    let probed_mm = probe_movie(&ffprobe, &mismatched).unwrap();
    assert!(probed_mm.video.is_some());
    assert!(probed_mm.audio.is_some());
    let mm_err = verify_probe_av_sync(&probed_mm, 320, 180, 24, 24, 48_000, 0.05).unwrap_err();
    assert!(
        matches!(mm_err, DeliveryError::Verification(ref m) if m.contains("mismatch")),
        "{mm_err}"
    );
}

#[test]
fn unsafe_output_paths_and_mismatched_configs_fail_closed() {
    let scratch = Scratch::new("paths");
    let real = scratch.0.join("real");
    fs::create_dir(&real).unwrap();

    // Empty path, `..` traversal, missing parent dir, directory destination.
    let bad_paths = [
        PathBuf::new(),
        real.join("..").join("real").join("out.mp4"),
        scratch.0.join("does_not_exist").join("out.mp4"),
        real.clone(),
    ];
    for p in &bad_paths {
        let err = validate_output_path(p).unwrap_err();
        assert!(
            matches!(err, DeliveryError::Config(_)),
            "expected Config error for {}: {err}",
            p.display()
        );
    }

    // Colliding manifest_path == output_path or sidecar_wav_path == output_path.
    let out = real.join("movie.mp4");
    let same_manifest = DeliveryConfig::uhd_4k(&out, 24).with_manifest_path(&out);
    assert!(matches!(same_manifest.validate(), Err(DeliveryError::Config(_))));
    let same_wav = DeliveryConfig::uhd_4k(&out, 24).with_sidecar_wav_path(&out);
    assert!(matches!(same_wav.validate(), Err(DeliveryError::Config(_))));

    // Invalid weights or tolerance.
    let bad_weights = DeliveryConfig::uhd_4k(&out, 24).with_progress_weights(
        DeliveryProgressWeights {
            audio_mixdown: 0.0,
            ..DeliveryProgressWeights::default()
        },
    );
    assert!(matches!(bad_weights.validate(), Err(DeliveryError::Config(_))));
    let bad_tol = DeliveryConfig::uhd_4k(&out, 24).with_av_duration_tolerance_secs(f64::NAN);
    assert!(matches!(bad_tol.validate(), Err(DeliveryError::Config(_))));

    // Mismatched mixdown fps or total_frames fails before touching disk.
    let (ffmpeg, ffprobe) = require_staged_ffmpeg_and_ffprobe();
    let (tl, source, mut wrong_fps_mix) = build_fixture(RATE);
    wrong_fps_mix.fps = VideoRate::FPS_30;
    let cfg = DeliveryConfig::uhd_4k(&out, 24)
        .with_cache_frames(2)
        .with_ffmpeg_path(&ffmpeg)
        .with_ffprobe_path(&ffprobe);
    let job = DeliveryJob::new(cfg).unwrap();
    let err = job
        .deliver(&tl, source, &wrong_fps_mix, &mut |_| {})
        .unwrap_err();
    assert!(matches!(err, DeliveryError::Config(_)), "{err}");
    assert!(!out.exists());

    // Symlinked directory, symlinked ancestor, and symlinked output/manifest destinations
    // are all rejected on Unix.
    #[cfg(unix)]
    {
        let elsewhere = Scratch::new("paths-target");
        fs::create_dir(elsewhere.0.join("sub")).unwrap();
        let dir_link = scratch.0.join("dir_link");
        std::os::unix::fs::symlink(&elsewhere.0, &dir_link).unwrap();

        let target_file = elsewhere.0.join("real_target.mp4");
        fs::write(&target_file, b"untouched").unwrap();
        let file_link = real.join("file_link.mp4");
        std::os::unix::fs::symlink(&target_file, &file_link).unwrap();

        let refused = [
            dir_link.join("a.mp4"),
            dir_link.join("sub").join("a.mp4"),
            file_link.clone(),
        ];
        for p in refused {
            let err = validate_output_path(&p).unwrap_err();
            assert!(
                matches!(err, DeliveryError::Config(_)),
                "expected Config error for symlink path {}: {err}",
                p.display()
            );
        }

        // Manifest pointing through a symlink is also refused.
        let cfg_sym_manifest = DeliveryConfig::uhd_4k(real.join("ok.mp4"), 24)
            .with_manifest_path(dir_link.join("manifest.json"));
        assert!(matches!(
            cfg_sym_manifest.validate(),
            Err(DeliveryError::Config(_))
        ));

        // Verify target file was never touched.
        assert_eq!(fs::read(&target_file).unwrap(), b"untouched");
    }

    // Valid Render4kConfig check sanity.
    let mut bad_render = DeliveryConfig::uhd_4k(&out, 24);
    bad_render.render = Render4kConfig::new(0);
    assert!(matches!(bad_render.validate(), Err(DeliveryError::Config(_))));
}
