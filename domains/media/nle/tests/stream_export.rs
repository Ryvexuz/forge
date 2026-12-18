//! End-to-end streaming export of file-backed NLE edits and mixed audio to
//! lossless FFV1 + FLAC Matroska via [`nle::MatroskaStreamSink`] (GAP8-01).
//!
//! Every source clip is a real FFV1/Matroska file written through
//! `CodecRegistry::royalty_free_only()`, bound via `FileVariantDecoder` +
//! `ProxyAssetRegistry` + `StreamingPreview`, rendered through
//! `StreamingRenderPipeline::render` into `MatroskaStreamSink::finish()`, and
//! reopened through both `FileVariantDecoder` and
//! `VideoStreamReader::open_with_registry` + `AudioStreamReader::open_with_registry`.

use mediaio::{
    audio::{AudioBuffer, AudioSampleFormat},
    codec::{
        AudioCodec, CodecBackendId, CodecId, CodecRegistry, ColorMetadata, Rational, VideoCodec,
        VideoStreamConfig,
    },
    limits::DecodeLimits,
    pattern::{generate_yuv420_frame, read_index},
    pipeline::{AudioStreamReader, MediaStreamWriter, StreamReaderOptions, VideoStreamReader},
    video::VideoFrame,
    yuv::{YuvSpec, rgb_to_yuv_bt709_limited, yuv420_to_rgba8},
};
use nle::{
    AudioMixer, Fade, FadeCurve, FileVariantDecoder, FileVariantSpec, FrameAudioSink,
    MatroskaExportConfig, MatroskaExportError, MatroskaStreamSink, NleTimeline, ProxyAssetRegistry,
    RenderedFrame, ResolutionTier, StereoF32, StreamingPreview, StreamingRenderPipeline, TrackKind,
    dissolve_srgb8,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

const FPS: u32 = 30;
/// 30_000 ticks/sec: 1000 ticks per frame and exact integer sample boundaries at 48 kHz.
const TPS: u64 = 30_000;
const STEP: u64 = TPS / FPS as u64;
const RATE: u32 = 48_000;
const SAMPLES_PER_FRAME: usize = (RATE / FPS) as usize;
const SRC_FRAMES: u32 = 8;
const SIZE: (u32, u32) = (320, 180);
const FULL_SIZE: (u32, u32) = (640, 360);
/// Tight cache budget: room for one full-resolution frame (4 proxy frames),
/// so rendering the 9-frame edit forces evictions while staying strictly bounded.
const CACHE_BUDGET: usize = (FULL_SIZE.0 * FULL_SIZE.1 * 4) as usize;

const ASSET_A: u32 = 1;
const ASSET_B: u32 = 2;
const AUDIO_MUSIC: u32 = 100;
const AUDIO_DIALOG: u32 = 200;

const BASE_A: u32 = 100;
const BASE_B: u32 = 200;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "broadsword_nle_stream_export_{tag}_{}_{seq}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn subdir(&self, name: &str) -> PathBuf {
        let sub = self.path.join(name);
        std::fs::create_dir_all(&sub).expect("create temp subdir");
        sub
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn dir_entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("dir entry").path())
        .collect();
    entries.sort();
    entries
}

fn bt709_limited() -> ColorMetadata {
    ColorMetadata {
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        full_range: Some(false),
    }
}

/// Source FFV1/Matroska clip on disk plus the exact BT.709 RGBA of each frame.
struct SourceClip {
    path: PathBuf,
    rgba: Vec<Vec<u8>>,
    base: u32,
}

fn write_source_mkv(path: &Path, size: (u32, u32), base: u32, frames: u32) -> SourceClip {
    let mut cfg = VideoStreamConfig::encode(VideoCodec::Ffv1, size.0, size.1, FPS);
    cfg.time_base = Rational::new(1, FPS as i32);
    cfg.color = Some(bt709_limited());
    let mut writer = MediaStreamWriter::create_with_registry(
        &CodecRegistry::royalty_free_only(),
        path,
        Some("matroska"),
        Some(&cfg),
        None,
    )
    .expect("create FFV1/Matroska source writer through royalty-free registry");
    assert_eq!(
        writer.video_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree),
        "source clip write must use FfmpegRoyaltyFree"
    );

    let mut rgba = Vec::with_capacity(frames as usize);
    for i in 0..frames {
        let mut frame = generate_yuv420_frame(size.0, size.1, base + i);
        frame.pts = i64::from(i);
        writer
            .write_video_frame(&frame)
            .expect("write FFV1 source frame");
        rgba.push(yuv420_to_rgba8(&frame, YuvSpec::BT709_LIMITED).expect("source frame rgba"));
    }
    assert_eq!(writer.video_frames_written(), u64::from(frames));
    writer.finish().expect("finish FFV1 source clip");

    SourceClip {
        path: path.to_path_buf(),
        rgba,
        base,
    }
}

/// Exact RGBA8 -> BT.709 limited YUV 4:2:0 conversion with 2x2 chroma averaging,
/// matching `movie.rs:266-281` and `MatroskaStreamSink`.
fn rgba_to_yuv420_bt709_limited(rgba: &[u8], width: u32, height: u32) -> VideoFrame {
    let w = width as usize;
    let h = height as usize;
    let cw = w / 2;
    let ch = h / 2;
    let mut y_plane = vec![0u8; w * h];
    let mut u_plane = vec![0u8; cw * ch];
    let mut v_plane = vec![0u8; cw * ch];

    for cy in 0..ch {
        for cx in 0..cw {
            let base = (cy * 2) * w + (cx * 2);
            let mut cb_sum = 0u16;
            let mut cr_sum = 0u16;
            for yi in [base, base + 1, base + w, base + w + 1] {
                let o = yi * 4;
                let (y, cb, cr) = rgb_to_yuv_bt709_limited(rgba[o], rgba[o + 1], rgba[o + 2]);
                y_plane[yi] = y;
                cb_sum += u16::from(cb);
                cr_sum += u16::from(cr);
            }
            let ci = cy * cw + cx;
            u_plane[ci] = ((cb_sum + 2) / 4) as u8;
            v_plane[ci] = ((cr_sum + 2) / 4) as u8;
        }
    }

    VideoFrame {
        width,
        height,
        y: y_plane,
        u: u_plane,
        v: v_plane,
        pts: 0,
    }
}

fn read_all_video_frames(path: &Path) -> (CodecBackendId, CodecId, Vec<VideoFrame>) {
    let limits = DecodeLimits::standard_4k();
    let mut reader = VideoStreamReader::open_with_registry(
        &CodecRegistry::royalty_free_only(),
        path,
        &limits,
        StreamReaderOptions::default(),
    )
    .expect("open output MKV video with royalty-free registry");
    let backend = reader.backend();
    let codec = reader.track().codec;
    let mut frames = Vec::new();
    let mut frame = VideoFrame {
        width: 0,
        height: 0,
        y: Vec::new(),
        u: Vec::new(),
        v: Vec::new(),
        pts: 0,
    };
    while reader
        .read_frame_into(&mut frame)
        .expect("decode video frame")
    {
        frames.push(frame.clone());
    }
    (backend, codec, frames)
}

fn read_all_stereo_pcm16(path: &Path) -> (CodecBackendId, CodecId, u32, Vec<[i16; 2]>) {
    let limits = DecodeLimits::standard_4k();
    let mut reader = AudioStreamReader::open_with_registry(
        &CodecRegistry::royalty_free_only(),
        path,
        &limits,
        StreamReaderOptions::default(),
    )
    .expect("open output MKV audio with royalty-free registry");
    let backend = reader.backend();
    let codec = reader.track().codec;
    let cfg = reader.config().clone();
    assert_eq!(cfg.channels, 2, "expected stereo FLAC output");
    assert_eq!(
        cfg.sample_format,
        AudioSampleFormat::I16,
        "expected 16-bit PCM decoded from FLAC"
    );

    let mut buf = AudioBuffer {
        sample_rate: cfg.sample_rate,
        channels: cfg.channels,
        format: cfg.sample_format,
        data: Vec::new(),
    };
    let mut pcm = Vec::new();
    while reader
        .read_audio_into(&mut buf)
        .expect("decode audio chunk")
    {
        assert_eq!(buf.sample_rate, cfg.sample_rate);
        assert_eq!(buf.channels, 2);
        assert_eq!(buf.format, AudioSampleFormat::I16);
        let (chunks, rem) = buf.data.as_chunks::<4>();
        assert!(rem.is_empty(), "stereo i16 byte alignment");
        for chunk in chunks {
            let l = i16::from_le_bytes([chunk[0], chunk[1]]);
            let r = i16::from_le_bytes([chunk[2], chunk[3]]);
            pcm.push([l, r]);
        }
    }
    (backend, codec, cfg.sample_rate, pcm)
}

/// Builds a 9-frame edit across two source clips with:
/// - frames 0..2: Clip 1 (Asset A, src 0..2)
/// - frame 2: hard cut into Clip 2 (Asset B, src 0..2)
/// - frames 4..6: 2-frame cross dissolve from Asset B (src 2..4) into Asset A (src 3..5)
/// - frame 6: pure Asset A (src 5)
/// - frame 7: gap frame (opaque black)
/// - frame 8: Clip 4 (Asset B, src 6)
///
/// Plus two audio tracks (`music` over 0..9, `dialog` over 2..7) with linear & equal-power fades.
fn build_full_edit_and_mixer() -> (NleTimeline, AudioMixer) {
    let mut tl = NleTimeline::new(TPS, u64::from(FPS), 4, 16);
    let v1 = tl.add_track("V1").unwrap();
    let a1 = tl.add_track_kind("music", TrackKind::Audio).unwrap();
    let a2 = tl.add_track_kind("dialog", TrackKind::Audio).unwrap();
    let src_len = u64::from(SRC_FRAMES) * STEP;

    tl.add_clip(v1, ASSET_A, 0, 2 * STEP, 0, src_len).unwrap();
    tl.add_clip(v1, ASSET_B, 2 * STEP, 2 * STEP, 0, src_len)
        .unwrap();
    let c3 = tl
        .add_clip(v1, ASSET_A, 4 * STEP, 3 * STEP, 3 * STEP, src_len)
        .unwrap();
    tl.set_dissolve(c3, 2).unwrap();
    // Frame 7 is intentionally left as a video gap.
    tl.add_clip(v1, ASSET_B, 8 * STEP, STEP, 6 * STEP, src_len)
        .unwrap();

    let music_clip = tl
        .add_clip(a1, AUDIO_MUSIC, 0, 9 * STEP, 0, 9 * STEP)
        .unwrap();
    let dialog_clip = tl
        .add_clip(a2, AUDIO_DIALOG, 2 * STEP, 5 * STEP, 0, 5 * STEP)
        .unwrap();

    let music_len = 9 * SAMPLES_PER_FRAME;
    let dialog_len = 5 * SAMPLES_PER_FRAME;
    let music_samples: Vec<StereoF32> = (0..music_len)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let l = 0.35 * (std::f32::consts::TAU * 440.0 * t).sin();
            let r = -0.30 * (std::f32::consts::TAU * 660.0 * t).cos();
            [l, r]
        })
        .collect();
    let dialog_samples: Vec<StereoF32> = (0..dialog_len)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let l = 0.40 * (std::f32::consts::TAU * 523.25 * t).sin();
            let r = 0.38 * (std::f32::consts::TAU * 783.99 * t).sin();
            [l, r]
        })
        .collect();

    let mut sources = BTreeMap::new();
    sources.insert(AUDIO_MUSIC, Arc::from(music_samples));
    sources.insert(AUDIO_DIALOG, Arc::from(dialog_samples));

    let mut fades = BTreeMap::new();
    fades.insert(
        music_clip,
        (
            Fade::new(2_400, FadeCurve::Linear),
            Fade::new(1_600, FadeCurve::EqualPower),
        ),
    );
    fades.insert(
        dialog_clip,
        (
            Fade::new(1_200, FadeCurve::EqualPower),
            Fade::new(1_200, FadeCurve::Linear),
        ),
    );

    let mut gains = BTreeMap::new();
    gains.insert(dialog_clip, -3.0);

    let mixer = AudioMixer::from_timeline(&tl, RATE, &sources, &fades, &gains)
        .expect("build two-track mixer from timeline");
    (tl, mixer)
}

type FilePreview = StreamingPreview<ProxyAssetRegistry<FileVariantDecoder>>;

fn bind_preview(tl: &NleTimeline, clip_a: &SourceClip, clip_b: &SourceClip) -> FilePreview {
    let mut registry =
        ProxyAssetRegistry::new(FileVariantDecoder::new(DecodeLimits::standard_4k()), FPS)
            .expect("create ProxyAssetRegistry");
    registry
        .declare_from_timeline(tl)
        .expect("declare assets from timeline");
    let mut preview = StreamingPreview::new(registry, FPS, FULL_SIZE, SIZE, CACHE_BUDGET)
        .expect("create StreamingPreview");
    preview
        .relink_file(ASSET_A, ResolutionTier::Proxy720p, &clip_a.path)
        .expect("bind clip A");
    preview
        .relink_file(ASSET_B, ResolutionTier::Proxy720p, &clip_b.path)
        .expect("bind clip B");
    assert!(
        preview
            .source_mut()
            .missing(ResolutionTier::Proxy720p)
            .is_empty()
    );
    preview
}

#[derive(Clone)]
struct ExpectedFrame {
    yuv: VideoFrame,
    roundtrip_rgba: Vec<u8>,
    pattern_index: Option<u32>,
    is_gap: bool,
    dissolve_pair: Option<(Vec<u8>, Vec<u8>)>,
}

fn expected_edit_frames(clip_a: &SourceClip, clip_b: &SourceClip) -> Vec<ExpectedFrame> {
    let black_rgba = [0u8, 0, 0, 255].repeat((SIZE.0 * SIZE.1) as usize);
    let make = |rgba: &[u8],
                pattern_index: Option<u32>,
                is_gap: bool,
                dissolve_pair: Option<(Vec<u8>, Vec<u8>)>| {
        let yuv = rgba_to_yuv420_bt709_limited(rgba, SIZE.0, SIZE.1);
        let roundtrip_rgba =
            yuv420_to_rgba8(&yuv, YuvSpec::BT709_LIMITED).expect("roundtrip expected rgba");
        ExpectedFrame {
            yuv,
            roundtrip_rgba,
            pattern_index,
            is_gap,
            dissolve_pair,
        }
    };

    let w1 = (1.0f64 / 3.0f64) as f32;
    let w2 = (2.0f64 / 3.0f64) as f32;
    let dis0 = dissolve_srgb8(&clip_b.rgba[2], &clip_a.rgba[3], w1);
    let dis1 = dissolve_srgb8(&clip_b.rgba[3], &clip_a.rgba[4], w2);

    vec![
        // 0: Clip 1 (Asset A, src 0)
        make(&clip_a.rgba[0], Some(clip_a.base), false, None),
        // 1: Clip 1 (Asset A, src 1)
        make(&clip_a.rgba[1], Some(clip_a.base + 1), false, None),
        // 2: Hard cut -> Clip 2 (Asset B, src 0)
        make(&clip_b.rgba[0], Some(clip_b.base), false, None),
        // 3: Clip 2 (Asset B, src 1)
        make(&clip_b.rgba[1], Some(clip_b.base + 1), false, None),
        // 4: Dissolve 1/3 (Asset B src 2 -> Asset A src 3)
        make(
            &dis0,
            None,
            false,
            Some((clip_b.rgba[2].clone(), clip_a.rgba[3].clone())),
        ),
        // 5: Dissolve 2/3 (Asset B src 3 -> Asset A src 4)
        make(
            &dis1,
            None,
            false,
            Some((clip_b.rgba[3].clone(), clip_a.rgba[4].clone())),
        ),
        // 6: Clip 3 pure (Asset A, src 5)
        make(&clip_a.rgba[5], Some(clip_a.base + 5), false, None),
        // 7: Gap frame (opaque black)
        make(&black_rgba, None, true, None),
        // 8: Clip 4 (Asset B, src 6)
        make(&clip_b.rgba[6], Some(clip_b.base + 6), false, None),
    ]
}

fn verify_exported_mkv(
    path: &Path,
    expected_frames: &[ExpectedFrame],
    expected_pcm: &[[i16; 2]],
    label: &str,
) {
    // 1. Reopen via VideoStreamReader::open_with_registry (royalty_free_only).
    let (v_backend, v_codec, decoded_yuv) = read_all_video_frames(path);
    assert_eq!(
        v_backend,
        CodecBackendId::FfmpegRoyaltyFree,
        "{label}: video read must use FfmpegRoyaltyFree"
    );
    assert_eq!(
        v_codec,
        CodecId::Video(VideoCodec::Ffv1),
        "{label}: output video codec must be FFV1"
    );
    assert_eq!(
        decoded_yuv.len(),
        expected_frames.len(),
        "{label}: exact decoded frame count via VideoStreamReader"
    );

    for (i, (got, want)) in decoded_yuv.iter().zip(expected_frames).enumerate() {
        assert_eq!(
            (got.width, got.height),
            SIZE,
            "{label} frame {i}: dimensions"
        );
        assert_eq!(got.y, want.yuv.y, "{label} frame {i}: Y plane parity");
        assert_eq!(got.u, want.yuv.u, "{label} frame {i}: U plane parity");
        assert_eq!(got.v, want.yuv.v, "{label} frame {i}: V plane parity");
        if want.is_gap {
            assert!(
                got.y.iter().all(|&b| b == 16),
                "{label} frame {i}: gap Y plane must be limited-range black (16)"
            );
            assert!(
                got.u.iter().all(|&b| b == 128) && got.v.iter().all(|&b| b == 128),
                "{label} frame {i}: gap chroma planes must be neutral (128)"
            );
        }
    }

    // 2. Reopen via FileVariantDecoder (validates container, FFV1, BT.709 colorimetry,
    //    exact frame count, constant cadence, and seeks).
    let mut decoder = FileVariantDecoder::new(DecodeLimits::standard_4k());
    assert_eq!(
        decoder.registry().restricted_to(),
        Some(CodecBackendId::FfmpegRoyaltyFree),
        "{label}: FileVariantDecoder must use FfmpegRoyaltyFree"
    );
    let spec = FileVariantSpec {
        frame_count: expected_frames.len() as u64,
        fps: FPS,
        width: SIZE.0,
        height: SIZE.1,
    };
    let variant = decoder
        .open(path, spec)
        .unwrap_or_else(|e| panic!("{label}: FileVariantDecoder::open failed: {e}"));

    // Check every frame sequentially, then a few reverse/random seeks.
    for (i, want) in expected_frames.iter().enumerate() {
        let rgba = decoder
            .decode_frame(&variant, i as u64, SIZE.0, SIZE.1)
            .unwrap_or_else(|e| panic!("{label}: FileVariantDecoder frame {i} failed: {e}"));
        assert_eq!(
            rgba, want.roundtrip_rgba,
            "{label} frame {i}: FileVariantDecoder RGBA parity"
        );
        if let Some(pat) = want.pattern_index {
            assert_eq!(
                read_index(&rgba, SIZE.0, SIZE.1).expect("pattern index"),
                pat,
                "{label} frame {i}: OCR pattern index"
            );
        }
        if want.is_gap {
            let (pixels, rem) = rgba.as_chunks::<4>();
            assert!(rem.is_empty(), "{label} frame {i}: RGBA byte alignment");
            assert!(
                pixels.iter().all(|px| *px == [0, 0, 0, 255]),
                "{label} frame {i}: gap RGBA must be opaque black"
            );
        }
        if let Some((ref out_rgba, ref inc_rgba)) = want.dissolve_pair {
            assert_ne!(
                &rgba, out_rgba,
                "{label} frame {i}: dissolve must differ from pure outgoing frame"
            );
            assert_ne!(
                &rgba, inc_rgba,
                "{label} frame {i}: dissolve must differ from pure incoming frame"
            );
        }
    }

    // Exact backward/random seek check via FileVariantDecoder.
    let last = (expected_frames.len() - 1) as u64;
    for seek_idx in [last, 0, last / 2] {
        let rgba = decoder
            .decode_frame(&variant, seek_idx, SIZE.0, SIZE.1)
            .expect("seek frame in exported MKV");
        assert_eq!(
            rgba, expected_frames[seek_idx as usize].roundtrip_rgba,
            "{label}: seek frame {seek_idx} parity"
        );
    }

    // 3. Reopen via AudioStreamReader::open_with_registry (royalty_free_only).
    let (a_backend, a_codec, a_rate, decoded_pcm) = read_all_stereo_pcm16(path);
    assert_eq!(
        a_backend,
        CodecBackendId::FfmpegRoyaltyFree,
        "{label}: audio read must use FfmpegRoyaltyFree"
    );
    assert_eq!(
        a_codec,
        CodecId::Audio(AudioCodec::Flac),
        "{label}: output audio codec must be FLAC"
    );
    assert_eq!(a_rate, RATE, "{label}: audio sample rate");
    assert_eq!(
        decoded_pcm, expected_pcm,
        "{label}: stereo PCM16 must match AudioMixer::mix_pcm16 exactly"
    );
}

#[test]
fn streams_full_and_partial_file_backed_edit_to_lossless_mkv() {
    let dir = TempDir::new("e2e");
    let clip_a = write_source_mkv(&dir.file("clip_a.mkv"), SIZE, BASE_A, SRC_FRAMES);
    let clip_b = write_source_mkv(&dir.file("clip_b.mkv"), SIZE, BASE_B, SRC_FRAMES);

    let (tl, mixer) = build_full_edit_and_mixer();
    let mut preview = bind_preview(&tl, &clip_a, &clip_b);
    let expected = expected_edit_frames(&clip_a, &clip_b);
    assert_eq!(expected.len(), 9);

    // --- Part A: Full edit render (0..9) ---
    let full_dir = dir.subdir("full_out");
    let full_path = full_dir.join("edit_full.mkv");
    let cfg = MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(RATE));
    let mut full_sink = MatroskaStreamSink::create(&full_path, cfg).expect("create full sink");
    assert_eq!(full_sink.video_backend(), CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(
        full_sink.audio_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );

    let full_render = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
        .render(&tl, &mut preview, Some(&mixer), &mut full_sink)
        .expect("render full edit into MatroskaStreamSink");
    assert_eq!(full_render.frames, 9);
    assert_eq!(full_render.gap_frames, 1);
    assert_eq!(full_render.transition_frames, 2);
    assert_eq!(full_render.audio_samples, 9 * SAMPLES_PER_FRAME as u64);
    assert_eq!(full_render.audio_non_finite, 0);
    assert_eq!(full_render.cache_budget_bytes, CACHE_BUDGET);
    assert!(full_render.peak_cache_bytes > 0);
    assert!(
        full_render.peak_cache_bytes <= CACHE_BUDGET,
        "full render peak cache {} exceeded budget {}",
        full_render.peak_cache_bytes,
        CACHE_BUDGET
    );
    assert!(
        full_render.cache_evictions > 0,
        "tight 2-frame cache budget must evict during 9-frame edit"
    );
    assert!(preview.stats().resident_bytes <= CACHE_BUDGET);
    assert!(preview.stats().peak_bytes <= CACHE_BUDGET);

    let full_export = full_sink.finish().expect("finish full MKV export");
    assert_eq!(full_export.output_path, full_path);
    assert!(full_export.output_bytes > 0);
    assert_eq!(
        full_export.output_bytes,
        std::fs::metadata(&full_path).expect("stat full mkv").len()
    );
    assert_eq!(
        (full_export.width, full_export.height, full_export.fps),
        (SIZE.0, SIZE.1, FPS)
    );
    assert_eq!(full_export.audio_sample_rate, Some(RATE));
    assert_eq!(full_export.video_frames, 9);
    assert_eq!(full_export.audio_samples, 9 * SAMPLES_PER_FRAME as u64);
    assert_eq!(full_export.audio_clipped_samples, 0);
    assert_eq!(full_export.video_backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(
        full_export.audio_backend,
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    assert_eq!(
        dir_entries(&full_dir),
        vec![full_path.clone()],
        "no leftover staging file after full finish()"
    );

    let (full_expected_pcm, full_mix_stats) = mixer.mix_pcm16(0, 9 * SAMPLES_PER_FRAME);
    assert_eq!(full_mix_stats.clipped, 0);
    assert_eq!(full_mix_stats.non_finite, 0);
    verify_exported_mkv(&full_path, &expected, &full_expected_pcm, "full edit");

    // --- Part B: Partial range render (1..5) ---
    let partial_dir = dir.subdir("partial_out");
    let partial_path = partial_dir.join("edit_partial_1_5.mkv");
    let mut partial_sink =
        MatroskaStreamSink::create(&partial_path, cfg).expect("create partial sink");
    assert_eq!(
        partial_sink.video_backend(),
        CodecBackendId::FfmpegRoyaltyFree
    );
    assert_eq!(
        partial_sink.audio_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );

    let partial_render = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
        .with_range(1..5)
        .render(&tl, &mut preview, Some(&mixer), &mut partial_sink)
        .expect("render partial range 1..5 into MatroskaStreamSink");
    assert_eq!(partial_render.frames, 4);
    assert_eq!(partial_render.gap_frames, 0);
    assert_eq!(partial_render.transition_frames, 1);
    assert_eq!(partial_render.audio_samples, 4 * SAMPLES_PER_FRAME as u64);
    assert_eq!(partial_render.cache_budget_bytes, CACHE_BUDGET);
    assert!(partial_render.peak_cache_bytes <= CACHE_BUDGET);
    assert!(preview.stats().resident_bytes <= CACHE_BUDGET);
    assert!(preview.stats().peak_bytes <= CACHE_BUDGET);

    let partial_export = partial_sink.finish().expect("finish partial MKV export");
    assert_eq!(partial_export.output_path, partial_path);
    assert_eq!(partial_export.video_frames, 4);
    assert_eq!(partial_export.audio_samples, 4 * SAMPLES_PER_FRAME as u64);
    assert_eq!(partial_export.audio_clipped_samples, 0);
    assert_eq!(
        partial_export.video_backend,
        CodecBackendId::FfmpegRoyaltyFree
    );
    assert_eq!(
        partial_export.audio_backend,
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    assert_eq!(
        dir_entries(&partial_dir),
        vec![partial_path.clone()],
        "no leftover staging file after partial finish()"
    );

    let (partial_expected_pcm, partial_mix_stats) =
        mixer.mix_pcm16(SAMPLES_PER_FRAME as u64, 4 * SAMPLES_PER_FRAME);
    assert_eq!(partial_mix_stats.clipped, 0);
    verify_exported_mkv(
        &partial_path,
        &expected[1..5],
        &partial_expected_pcm,
        "partial 1..5",
    );
}

#[test]
fn counts_clipped_audio_matching_mixer_and_supports_video_only_export() {
    let dir = TempDir::new("clip_and_video_only");
    let clip_a = write_source_mkv(&dir.file("clip_a.mkv"), SIZE, BASE_A, SRC_FRAMES);

    let mut tl = NleTimeline::new(TPS, u64::from(FPS), 2, 8);
    let v1 = tl.add_track("V1").unwrap();
    let a1 = tl.add_track_kind("hot", TrackKind::Audio).unwrap();
    let src_len = u64::from(SRC_FRAMES) * STEP;
    tl.add_clip(v1, ASSET_A, 0, 2 * STEP, 0, src_len).unwrap();
    tl.add_clip(a1, AUDIO_MUSIC, 0, 2 * STEP, 0, 2 * STEP)
        .unwrap();

    // Hot signal that clips on both channels on half the samples.
    let hot_len = 2 * SAMPLES_PER_FRAME;
    let hot_samples: Vec<StereoF32> = (0..hot_len)
        .map(|i| {
            if i % 2 == 0 {
                [1.5, -1.25]
            } else {
                [0.5, -0.5]
            }
        })
        .collect();
    let mut sources = BTreeMap::new();
    sources.insert(AUDIO_MUSIC, Arc::from(hot_samples));
    let mixer = AudioMixer::from_timeline(&tl, RATE, &sources, &BTreeMap::new(), &BTreeMap::new())
        .expect("hot audio mixer");

    let mut registry =
        ProxyAssetRegistry::new(FileVariantDecoder::new(DecodeLimits::standard_4k()), FPS)
            .expect("registry");
    registry.declare_from_timeline(&tl).unwrap();
    let mut preview = StreamingPreview::new(registry, FPS, FULL_SIZE, SIZE, CACHE_BUDGET).unwrap();
    preview
        .relink_file(ASSET_A, ResolutionTier::Proxy720p, &clip_a.path)
        .unwrap();

    // 1. Overloaded audio counts clipped channel samples matching AudioMixer::mix_pcm16.
    let hot_path = dir.file("hot.mkv");
    let mut hot_sink = MatroskaStreamSink::create(
        &hot_path,
        MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(RATE)),
    )
    .expect("create hot sink");
    StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
        .render(&tl, &mut preview, Some(&mixer), &mut hot_sink)
        .expect("render hot edit");
    let hot_report = hot_sink.finish().expect("finish hot mkv");
    let (expected_pcm, expected_stats) = mixer.mix_pcm16(0, hot_len);
    assert!(expected_stats.clipped > 0);
    assert_eq!(hot_report.audio_clipped_samples, expected_stats.clipped);
    assert_eq!(hot_report.video_backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(
        hot_report.audio_backend,
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    let (a_backend, _, _, decoded_pcm) = read_all_stereo_pcm16(&hot_path);
    assert_eq!(a_backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(decoded_pcm, expected_pcm);

    // 2. Video-only export writes FFV1 without an audio stream.
    let video_only_path = dir.file("video_only.mkv");
    let mut vo_sink = MatroskaStreamSink::create(
        &video_only_path,
        MatroskaExportConfig::video_only(SIZE.0, SIZE.1, FPS),
    )
    .expect("create video-only sink");
    assert_eq!(vo_sink.video_backend(), CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(vo_sink.audio_backend(), None);
    StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
        .render(&tl, &mut preview, None, &mut vo_sink)
        .expect("render video-only edit");
    let vo_report = vo_sink.finish().expect("finish video-only mkv");
    assert_eq!(vo_report.audio_sample_rate, None);
    assert_eq!(vo_report.audio_backend, None);
    assert_eq!(vo_report.audio_samples, 0);
    assert_eq!(vo_report.video_frames, 2);

    let (v_backend, v_codec, decoded_yuv) = read_all_video_frames(&video_only_path);
    assert_eq!(v_backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(v_codec, CodecId::Video(VideoCodec::Ffv1));
    assert_eq!(decoded_yuv.len(), 2);
    assert!(
        AudioStreamReader::open_with_registry(
            &CodecRegistry::royalty_free_only(),
            &video_only_path,
            &DecodeLimits::standard_4k(),
            StreamReaderOptions::default(),
        )
        .is_err(),
        "video-only export must have no audio track"
    );
}

fn dummy_frame<'a>(
    index: u64,
    width: u32,
    height: u32,
    rgba: &'a [u8],
    audio: &'a [StereoF32],
) -> RenderedFrame<'a> {
    RenderedFrame {
        index,
        tick: index * STEP,
        width,
        height,
        rgba,
        incoming: None,
        outgoing: None,
        transition: None,
        audio_first_sample: index * audio.len() as u64,
        audio,
    }
}

#[test]
fn rejects_non_finite_audio_before_writing_and_cleans_up_staging() {
    let dir = TempDir::new("non_finite_audio");
    let black = [0u8, 0, 0, 255].repeat((SIZE.0 * SIZE.1) as usize);
    let good_audio = vec![[0.25f32, -0.25]; SAMPLES_PER_FRAME];

    for (tag, bad_sample) in [
        ("nan", [f32::NAN, 0.0]),
        ("pos_inf", [0.0, f32::INFINITY]),
        ("neg_inf", [f32::NEG_INFINITY, 0.1]),
    ] {
        let out_dir = dir.subdir(tag);
        let dest = out_dir.join(format!("{tag}.mkv"));
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(RATE)),
        )
        .expect("create sink");

        // Frame 0 succeeds.
        sink.write_rendered_frame(&dummy_frame(0, SIZE.0, SIZE.1, &black, &good_audio))
            .expect("frame 0 valid");
        assert_eq!(sink.video_frames_written(), 1);
        assert_eq!(sink.audio_samples_written(), SAMPLES_PER_FRAME as u64);

        // Frame 1 contains a non-finite sample and must be rejected BEFORE writing video or audio.
        let mut bad_audio = good_audio.clone();
        bad_audio[17] = bad_sample;
        let err = sink
            .write_rendered_frame(&dummy_frame(1, SIZE.0, SIZE.1, &black, &bad_audio))
            .expect_err("non-finite audio must be rejected");
        assert!(
            matches!(
                err,
                MatroskaExportError::NonFiniteAudio {
                    frame_index: 1,
                    count: 1
                }
            ),
            "{tag}: unexpected error {err:?}"
        );
        assert_eq!(
            sink.video_frames_written(),
            1,
            "{tag}: video frame must not be written when audio is non-finite"
        );
        assert_eq!(
            sink.audio_samples_written(),
            SAMPLES_PER_FRAME as u64,
            "{tag}: audio samples must not be written when audio is non-finite"
        );
        drop(sink);
        assert!(!dest.exists(), "{tag}: destination must not exist");
        assert!(
            dir_entries(&out_dir).is_empty(),
            "{tag}: no staging temp file may remain"
        );
    }

    // Also test rejection inside StreamingRenderPipeline::render when two finite
    // audio tracks overflow to +Inf on frame 1 during mixing.
    let clip_a = write_source_mkv(&dir.file("clip_a.mkv"), SIZE, BASE_A, SRC_FRAMES);
    let mut tl = NleTimeline::new(TPS, u64::from(FPS), 4, 8);
    let v1 = tl.add_track("V1").unwrap();
    let a1 = tl.add_track_kind("a1", TrackKind::Audio).unwrap();
    let a2 = tl.add_track_kind("a2", TrackKind::Audio).unwrap();
    tl.add_clip(v1, ASSET_A, 0, 2 * STEP, 0, u64::from(SRC_FRAMES) * STEP)
        .unwrap();
    tl.add_clip(a1, AUDIO_MUSIC, 0, 2 * STEP, 0, 2 * STEP)
        .unwrap();
    tl.add_clip(a2, AUDIO_DIALOG, 0, 2 * STEP, 0, 2 * STEP)
        .unwrap();
    let mut track1 = vec![[0.1f32, -0.1]; 2 * SAMPLES_PER_FRAME];
    let mut track2 = vec![[0.1f32, -0.1]; 2 * SAMPLES_PER_FRAME];
    // Finite per-track samples whose sum overflows f32::MAX into +Inf on frame 1.
    track1[SAMPLES_PER_FRAME + 10] = [3.0e38_f32, 0.0];
    track2[SAMPLES_PER_FRAME + 10] = [3.0e38_f32, 0.0];
    let mut sources = BTreeMap::new();
    sources.insert(AUDIO_MUSIC, Arc::from(track1));
    sources.insert(AUDIO_DIALOG, Arc::from(track2));
    let mixer = AudioMixer::from_timeline(&tl, RATE, &sources, &BTreeMap::new(), &BTreeMap::new())
        .expect("mixer with finite tracks that overflow when summed");
    let mut registry =
        ProxyAssetRegistry::new(FileVariantDecoder::new(DecodeLimits::standard_4k()), FPS).unwrap();
    registry.declare_from_timeline(&tl).unwrap();
    let mut preview = StreamingPreview::new(registry, FPS, FULL_SIZE, SIZE, CACHE_BUDGET).unwrap();
    preview
        .relink_file(ASSET_A, ResolutionTier::Proxy720p, &clip_a.path)
        .unwrap();

    let pipe_dir = dir.subdir("pipeline_inf");
    let pipe_dest = pipe_dir.join("inf.mkv");
    {
        let mut sink = MatroskaStreamSink::create(
            &pipe_dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(RATE)),
        )
        .expect("create pipeline sink");
        let err = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
            .render(&tl, &mut preview, Some(&mixer), &mut sink)
            .expect_err("pipeline must fail on non-finite mixed audio");
        assert!(
            err.to_lowercase().contains("non-finite") || err.to_lowercase().contains("finite"),
            "unexpected pipeline error: {err}"
        );
        assert_eq!(
            sink.video_frames_written(),
            1,
            "frame 0 wrote before frame 1 non-finite rejection"
        );
    }
    assert!(!pipe_dest.exists());
    assert!(
        dir_entries(&pipe_dir).is_empty(),
        "pipeline abort on non-finite audio must leave no staging file"
    );
}

#[test]
fn rejects_mismatched_frame_dimensions_and_rgba_length() {
    let dir = TempDir::new("dim_mismatch");
    let good_rgba = [0u8, 0, 0, 255].repeat((SIZE.0 * SIZE.1) as usize);

    // Case 1: Wrong (width, height).
    let dim_dir = dir.subdir("wrong_dims");
    let dim_dest = dim_dir.join("wrong_dims.mkv");
    {
        let mut sink = MatroskaStreamSink::create(
            &dim_dest,
            MatroskaExportConfig::video_only(SIZE.0, SIZE.1, FPS),
        )
        .expect("create sink");
        sink.write_rendered_frame(&dummy_frame(0, SIZE.0, SIZE.1, &good_rgba, &[]))
            .expect("frame 0 valid");
        let small_rgba = [0u8, 0, 0, 255].repeat((160 * 90) as usize);
        let err = sink
            .write_rendered_frame(&dummy_frame(1, 160, 90, &small_rgba, &[]))
            .expect_err("mismatched dimensions must fail");
        assert_eq!(
            err,
            MatroskaExportError::FrameDimensionsMismatch {
                expected: SIZE,
                found: (160, 90),
            }
        );
        assert_eq!(sink.video_frames_written(), 1);
    }
    assert!(!dim_dest.exists());
    assert!(
        dir_entries(&dim_dir).is_empty(),
        "mismatched dimensions must leave no staging file"
    );

    // Case 2: Declared dimensions match but RGBA buffer length is wrong.
    let len_dir = dir.subdir("wrong_len");
    let len_dest = len_dir.join("wrong_len.mkv");
    {
        let mut sink = MatroskaStreamSink::create(
            &len_dest,
            MatroskaExportConfig::video_only(SIZE.0, SIZE.1, FPS),
        )
        .expect("create sink");
        let short_rgba = &good_rgba[..good_rgba.len() - 4];
        let err = sink
            .write_rendered_frame(&dummy_frame(0, SIZE.0, SIZE.1, short_rgba, &[]))
            .expect_err("truncated RGBA slice must fail");
        assert_eq!(
            err,
            MatroskaExportError::RgbaLengthMismatch {
                expected: good_rgba.len(),
                found: short_rgba.len(),
            }
        );
        assert_eq!(sink.video_frames_written(), 0);
    }
    assert!(!len_dest.exists());
    assert!(
        dir_entries(&len_dir).is_empty(),
        "RGBA length mismatch must leave no staging file"
    );
}

#[test]
fn rejects_existing_symlinked_and_invalid_destinations_without_clobbering() {
    let dir = TempDir::new("dest_guards");
    let cfg = MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(RATE));

    // 1. Existing destination is rejected and left completely unmodified.
    let exist_dir = dir.subdir("existing");
    let existing = exist_dir.join("already_here.mkv");
    let sentinel = b"do-not-clobber-existing-matroska-sentinel";
    std::fs::write(&existing, sentinel).expect("write sentinel file");
    let err = MatroskaStreamSink::create(&existing, cfg)
        .err()
        .expect("existing destination must be rejected");
    assert!(
        matches!(err, MatroskaExportError::DestinationExists(_)),
        "expected DestinationExists, got {err:?}"
    );
    assert_eq!(
        std::fs::read(&existing).expect("read sentinel"),
        sentinel,
        "existing destination must be left unmodified"
    );
    assert_eq!(
        dir_entries(&exist_dir),
        vec![existing],
        "rejecting existing destination must leave no staging file"
    );

    // 2. Symlinked destinations (file symlink, dangling symlink, symlinked parent dir).
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let link_dir = dir.subdir("symlinks");
        let real_target = link_dir.join("real_target.mkv");
        let target_bytes = b"precious-target-data";
        std::fs::write(&real_target, target_bytes).expect("write target");

        // File symlink pointing to an existing file.
        let file_link = link_dir.join("link_to_existing.mkv");
        symlink(&real_target, &file_link).expect("create file symlink");
        let err = MatroskaStreamSink::create(&file_link, cfg)
            .err()
            .expect("symlinked destination must be rejected");
        assert!(
            matches!(err, MatroskaExportError::UnsafeDestination { .. }),
            "expected UnsafeDestination for file symlink, got {err:?}"
        );
        assert_eq!(
            std::fs::read(&real_target).expect("read target"),
            target_bytes,
            "symlink target must be unmodified"
        );

        // Dangling symlink pointing to a non-existent path.
        let missing_target = link_dir.join("does_not_exist.mkv");
        let dangling_link = link_dir.join("dangling.mkv");
        symlink(&missing_target, &dangling_link).expect("create dangling symlink");
        let err = MatroskaStreamSink::create(&dangling_link, cfg)
            .err()
            .expect("dangling symlink destination must be rejected");
        assert!(
            matches!(err, MatroskaExportError::UnsafeDestination { .. }),
            "expected UnsafeDestination for dangling symlink, got {err:?}"
        );
        assert!(
            !missing_target.exists(),
            "dangling target must not be created"
        );
        let mut expected_link_entries = vec![real_target, file_link, dangling_link];
        expected_link_entries.sort();
        assert_eq!(
            dir_entries(&link_dir),
            expected_link_entries,
            "rejected symlinks must leave no staging temp files"
        );

        // Destination inside a symlinked parent directory.
        let real_sub = dir.subdir("real_sub");
        let alias_sub = dir.file("alias_sub");
        symlink(&real_sub, &alias_sub).expect("create directory symlink");
        let via_alias = alias_sub.join("exported.mkv");
        let err = MatroskaStreamSink::create(&via_alias, cfg)
            .err()
            .expect("destination under symlinked directory must be rejected");
        assert!(
            matches!(err, MatroskaExportError::UnsafeDestination { .. }),
            "expected UnsafeDestination for symlinked parent, got {err:?}"
        );
        assert!(
            dir_entries(&real_sub).is_empty(),
            "no file or staging file may be written through a symlinked parent dir"
        );
    }

    // 3. Invalid config parameters are rejected before creating any file on disk.
    let bad_dir = dir.subdir("bad_cfg");
    for (name, bad_cfg) in [
        ("odd_w.mkv", MatroskaExportConfig::video_only(321, 180, FPS)),
        ("odd_h.mkv", MatroskaExportConfig::video_only(320, 181, FPS)),
        ("zero_w.mkv", MatroskaExportConfig::video_only(0, 180, FPS)),
        (
            "zero_fps.mkv",
            MatroskaExportConfig::video_only(320, 180, 0),
        ),
        (
            "bad_rate.mkv",
            MatroskaExportConfig::new(320, 180, FPS, Some(1_000)),
        ),
    ] {
        let dest = bad_dir.join(name);
        let err = MatroskaStreamSink::create(&dest, bad_cfg)
            .err()
            .unwrap_or_else(|| panic!("{name}: invalid config must be rejected"));
        assert!(
            matches!(err, MatroskaExportError::InvalidConfig(_)),
            "{name}: expected InvalidConfig, got {err:?}"
        );
    }
    assert!(
        dir_entries(&bad_dir).is_empty(),
        "invalid configs must create no files"
    );
}

#[test]
fn mid_render_abort_leaves_no_destination_or_staging_file() {
    let dir = TempDir::new("abort");

    // Case A: Drop sink mid-stream without calling finish().
    let drop_dir = dir.subdir("drop_without_finish");
    let drop_dest = drop_dir.join("aborted_drop.mkv");
    {
        let mut sink = MatroskaStreamSink::create(
            &drop_dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(RATE)),
        )
        .expect("create sink");
        let black = [0u8, 0, 0, 255].repeat((SIZE.0 * SIZE.1) as usize);
        let silence = vec![[0.0f32, 0.0]; SAMPLES_PER_FRAME];
        sink.write_rendered_frame(&dummy_frame(0, SIZE.0, SIZE.1, &black, &silence))
            .expect("write frame 0");
        sink.write_rendered_frame(&dummy_frame(1, SIZE.0, SIZE.1, &black, &silence))
            .expect("write frame 1");

        // Destination must NOT exist before finish(); only the sibling staging file exists.
        assert!(
            !drop_dest.exists(),
            "destination must not appear before finish()"
        );
        let live_entries = dir_entries(&drop_dir);
        assert_eq!(
            live_entries.len(),
            1,
            "expected exactly one sibling staging file while streaming, found {live_entries:?}"
        );
        assert_ne!(live_entries[0], drop_dest);
    }
    assert!(!drop_dest.exists(), "dropped sink must not publish output");
    assert!(
        dir_entries(&drop_dir).is_empty(),
        "dropped sink must remove its sibling staging file"
    );

    // Case B: Mid-render failure inside StreamingRenderPipeline::render (unbound second asset).
    let clip_a = write_source_mkv(&dir.file("clip_a.mkv"), SIZE, BASE_A, SRC_FRAMES);
    let mut tl = NleTimeline::new(TPS, u64::from(FPS), 2, 8);
    let v1 = tl.add_track("V1").unwrap();
    let src_len = u64::from(SRC_FRAMES) * STEP;
    tl.add_clip(v1, ASSET_A, 0, 2 * STEP, 0, src_len).unwrap();
    // Asset B is declared by the timeline but intentionally left unbound so frame 2 fails.
    tl.add_clip(v1, ASSET_B, 2 * STEP, 2 * STEP, 0, src_len)
        .unwrap();

    let mut registry =
        ProxyAssetRegistry::new(FileVariantDecoder::new(DecodeLimits::standard_4k()), FPS).unwrap();
    registry.declare_from_timeline(&tl).unwrap();
    let mut preview = StreamingPreview::new(registry, FPS, FULL_SIZE, SIZE, CACHE_BUDGET).unwrap();
    preview
        .relink_file(ASSET_A, ResolutionTier::Proxy720p, &clip_a.path)
        .unwrap();

    let pipe_dir = dir.subdir("pipeline_abort");
    let pipe_dest = pipe_dir.join("aborted_pipeline.mkv");
    {
        let mut sink = MatroskaStreamSink::create(
            &pipe_dest,
            MatroskaExportConfig::video_only(SIZE.0, SIZE.1, FPS),
        )
        .expect("create sink");
        let err = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
            .render(&tl, &mut preview, None, &mut sink)
            .expect_err("unbound asset B must abort render mid-stream");
        assert!(
            err.contains("no media bound"),
            "expected unbound media error, got: {err}"
        );
        assert_eq!(
            sink.video_frames_written(),
            2,
            "frames 0..2 were written before aborting on frame 2"
        );
        assert!(!pipe_dest.exists());
    }
    assert!(
        !pipe_dest.exists(),
        "mid-render pipeline abort must leave no destination file"
    );
    assert!(
        dir_entries(&pipe_dir).is_empty(),
        "mid-render pipeline abort must leave no sibling staging temp file"
    );
}

fn write_source_mkv_at_fps(
    path: &Path,
    size: (u32, u32),
    fps: u32,
    base: u32,
    frames: u32,
) -> SourceClip {
    let mut cfg = VideoStreamConfig::encode(VideoCodec::Ffv1, size.0, size.1, fps);
    cfg.time_base = Rational::new(1, fps as i32);
    cfg.color = Some(bt709_limited());
    let mut writer = MediaStreamWriter::create_with_registry(
        &CodecRegistry::royalty_free_only(),
        path,
        Some("matroska"),
        Some(&cfg),
        None,
    )
    .expect("create FFV1/Matroska source writer through royalty-free registry");
    assert_eq!(
        writer.video_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree),
        "source clip write must use FfmpegRoyaltyFree"
    );

    let mut rgba = Vec::with_capacity(frames as usize);
    for i in 0..frames {
        let mut frame = generate_yuv420_frame(size.0, size.1, base + i);
        frame.pts = i64::from(i);
        writer
            .write_video_frame(&frame)
            .expect("write FFV1 source frame");
        rgba.push(yuv420_to_rgba8(&frame, YuvSpec::BT709_LIMITED).expect("source frame rgba"));
    }
    assert_eq!(writer.video_frames_written(), u64::from(frames));
    writer.finish().expect("finish FFV1 source clip");

    SourceClip {
        path: path.to_path_buf(),
        rgba,
        base,
    }
}

fn dummy_frame_at<'a>(
    index: u64,
    audio_first_sample: u64,
    rgba: &'a [u8],
    audio: &'a [StereoF32],
) -> RenderedFrame<'a> {
    RenderedFrame {
        index,
        tick: index * STEP,
        width: SIZE.0,
        height: SIZE.1,
        rgba,
        incoming: None,
        outgoing: None,
        transition: None,
        audio_first_sample,
        audio,
    }
}

#[test]
fn rejects_missing_mixer_and_mismatched_sample_rate_in_pipeline() {
    let dir = TempDir::new("pipeline_audio_validation");
    let clip_a = write_source_mkv(&dir.file("clip_a.mkv"), SIZE, BASE_A, SRC_FRAMES);

    let mut tl = NleTimeline::new(TPS, u64::from(FPS), 2, 8);
    let v1 = tl.add_track("V1").unwrap();
    let a1 = tl.add_track_kind("a1", TrackKind::Audio).unwrap();
    let src_len = u64::from(SRC_FRAMES) * STEP;
    tl.add_clip(v1, ASSET_A, 0, 3 * STEP, 0, src_len).unwrap();
    tl.add_clip(a1, AUDIO_MUSIC, 0, 3 * STEP, 0, 3 * STEP)
        .unwrap();

    let mut registry =
        ProxyAssetRegistry::new(FileVariantDecoder::new(DecodeLimits::standard_4k()), FPS).unwrap();
    registry.declare_from_timeline(&tl).unwrap();
    let mut preview = StreamingPreview::new(registry, FPS, FULL_SIZE, SIZE, CACHE_BUDGET).unwrap();
    preview
        .relink_file(ASSET_A, ResolutionTier::Proxy720p, &clip_a.path)
        .unwrap();

    let make_mixer = |sample_rate: u32| {
        let len = (3 * u64::from(sample_rate) / u64::from(FPS)) as usize;
        let samples: Vec<StereoF32> = (0..len)
            .map(|i| {
                let t = i as f32 / sample_rate as f32;
                [
                    0.25 * (std::f32::consts::TAU * 440.0 * t).sin(),
                    -0.25 * (std::f32::consts::TAU * 554.37 * t).cos(),
                ]
            })
            .collect();
        let mut sources = BTreeMap::new();
        sources.insert(AUDIO_MUSIC, Arc::from(samples));
        AudioMixer::from_timeline(
            &tl,
            sample_rate,
            &sources,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .expect("build audio mixer")
    };
    let mixer_48k = make_mixer(48_000);
    let mixer_44k = make_mixer(44_100);

    // 1. No mixer (`None`) into an audio-enabled sink fails with MissingAudio.
    {
        let out_dir = dir.subdir("no_mixer");
        let dest = out_dir.join("no_mixer.mkv");
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(48_000)),
        )
        .expect("create audio-enabled sink");

        let err = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
            .render(&tl, &mut preview, None, &mut sink)
            .expect_err("render without mixer into audio-enabled sink must fail");
        let expected = MatroskaExportError::MissingAudio {
            frame_index: 0,
            sample_rate: 48_000,
        };
        assert_eq!(err, expected.to_string());
        assert_eq!(sink.video_frames_written(), 0);
        assert_eq!(sink.audio_samples_written(), 0);
        assert!(
            !dest.exists() && dir_entries(&out_dir).is_empty(),
            "staging file must be cleaned up immediately on MissingAudio"
        );
        assert!(
            matches!(sink.finish(), Err(MatroskaExportError::Aborted(_))),
            "finish() on aborted sink must fail"
        );
        assert!(!dest.exists());
        assert!(dir_entries(&out_dir).is_empty());
    }

    // 2. 44.1 kHz mixer into a 48 kHz sink fails with AudioBlockLengthMismatch.
    {
        let out_dir = dir.subdir("mixer_44k_sink_48k");
        let dest = out_dir.join("mismatch_44_48.mkv");
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(48_000)),
        )
        .expect("create 48 kHz sink");

        let err = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
            .render(&tl, &mut preview, Some(&mixer_44k), &mut sink)
            .expect_err("44.1 kHz mixer into 48 kHz sink must fail");
        let expected = MatroskaExportError::AudioBlockLengthMismatch {
            frame_index: 0,
            expected_min: 1_600,
            expected_max: 1_600,
            found: 1_470,
            sample_rate: 48_000,
            fps: FPS,
        };
        assert_eq!(err, expected.to_string());
        assert_eq!(sink.video_frames_written(), 0);
        assert_eq!(sink.audio_samples_written(), 0);
        assert!(
            !dest.exists() && dir_entries(&out_dir).is_empty(),
            "staging file must be cleaned up immediately on 44.1k->48k mismatch"
        );
        assert!(matches!(
            sink.finish(),
            Err(MatroskaExportError::Aborted(_))
        ));
        assert!(!dest.exists());
        assert!(dir_entries(&out_dir).is_empty());
    }

    // 3. 48 kHz mixer into a 44.1 kHz sink fails with AudioBlockLengthMismatch.
    {
        let out_dir = dir.subdir("mixer_48k_sink_44k");
        let dest = out_dir.join("mismatch_48_44.mkv");
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(44_100)),
        )
        .expect("create 44.1 kHz sink");

        let err = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
            .render(&tl, &mut preview, Some(&mixer_48k), &mut sink)
            .expect_err("48 kHz mixer into 44.1 kHz sink must fail");
        let expected = MatroskaExportError::AudioBlockLengthMismatch {
            frame_index: 0,
            expected_min: 1_470,
            expected_max: 1_470,
            found: 1_600,
            sample_rate: 44_100,
            fps: FPS,
        };
        assert_eq!(err, expected.to_string());
        assert_eq!(sink.video_frames_written(), 0);
        assert_eq!(sink.audio_samples_written(), 0);
        assert!(
            !dest.exists() && dir_entries(&out_dir).is_empty(),
            "staging file must be cleaned up immediately on 48k->44.1k mismatch"
        );
        assert!(matches!(
            sink.finish(),
            Err(MatroskaExportError::Aborted(_))
        ));
        assert!(!dest.exists());
        assert!(dir_entries(&out_dir).is_empty());
    }

    // 4. Subtle close-rate mismatch (44_112 Hz mixer into 44_100 Hz sink at 24 fps):
    //    frame 0 passes per-frame bounds (1838 in 1837..=1838), then frame 1 fails
    //    the cumulative sample-count check (3676 outside 3675..=3675) and cleans up staging.
    {
        const FPS_24: u32 = 24;
        const TPS_24: u64 = 24_000;
        const STEP_24: u64 = TPS_24 / FPS_24 as u64;
        let clip_24 =
            write_source_mkv_at_fps(&dir.file("clip_24.mkv"), SIZE, FPS_24, BASE_A, SRC_FRAMES);

        let mut tl24 = NleTimeline::new(TPS_24, u64::from(FPS_24), 2, 8);
        let v1_24 = tl24.add_track("V1").unwrap();
        let a1_24 = tl24.add_track_kind("a1", TrackKind::Audio).unwrap();
        tl24.add_clip(
            v1_24,
            ASSET_A,
            0,
            4 * STEP_24,
            0,
            u64::from(SRC_FRAMES) * STEP_24,
        )
        .unwrap();
        tl24.add_clip(a1_24, AUDIO_MUSIC, 0, 4 * STEP_24, 0, 4 * STEP_24)
            .unwrap();

        let drift_rate = 44_112u32; // 44_112 / 24 == 1_838 samples/frame exact
        let mut sources = BTreeMap::new();
        sources.insert(AUDIO_MUSIC, Arc::from(vec![[0.1f32, -0.1]; 4 * 1_838]));
        let drift_mixer = AudioMixer::from_timeline(
            &tl24,
            drift_rate,
            &sources,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .expect("build 44_112 Hz mixer");

        let mut reg24 =
            ProxyAssetRegistry::new(FileVariantDecoder::new(DecodeLimits::standard_4k()), FPS_24)
                .unwrap();
        reg24.declare_from_timeline(&tl24).unwrap();
        let mut prev24 =
            StreamingPreview::new(reg24, FPS_24, FULL_SIZE, SIZE, CACHE_BUDGET).unwrap();
        prev24
            .relink_file(ASSET_A, ResolutionTier::Proxy720p, &clip_24.path)
            .unwrap();

        let out_dir = dir.subdir("subtle_rate_drift");
        let dest = out_dir.join("drift_44112_44100.mkv");
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS_24, Some(44_100)),
        )
        .expect("create 44.1 kHz @ 24 fps sink");

        let err = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
            .render(&tl24, &mut prev24, Some(&drift_mixer), &mut sink)
            .expect_err(
                "44_112 Hz mixer into 44_100 Hz sink at 24 fps must fail on cumulative drift",
            );
        let expected = MatroskaExportError::AudioSampleCountMismatch {
            frame_index: 1,
            expected_min: 3_675,
            expected_max: 3_675,
            found: 3_676,
            sample_rate: 44_100,
            fps: FPS_24,
        };
        assert_eq!(err, expected.to_string());
        assert_eq!(sink.video_frames_written(), 1);
        assert_eq!(sink.audio_samples_written(), 1_838);
        assert!(
            !dest.exists() && dir_entries(&out_dir).is_empty(),
            "staging file must be cleaned up immediately on cumulative drift"
        );
        assert!(matches!(
            sink.finish(),
            Err(MatroskaExportError::Aborted(_))
        ));
        assert!(!dest.exists());
        assert!(dir_entries(&out_dir).is_empty());
    }
}

#[test]
fn rejects_invalid_audio_blocks_and_offsets_via_direct_sink_api() {
    let dir = TempDir::new("direct_sink_audio_validation");
    let black = [0u8, 0, 0, 255].repeat((SIZE.0 * SIZE.1) as usize);
    let silence_1600 = vec![[0.0f32, 0.0]; SAMPLES_PER_FRAME];

    // 1a. Empty audio block on frame 0 via write_rendered_frame.
    {
        let out_dir = dir.subdir("empty_frame0");
        let dest = out_dir.join("empty0.mkv");
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(RATE)),
        )
        .expect("create sink");
        let err = sink
            .write_rendered_frame(&dummy_frame_at(0, 0, &black, &[]))
            .expect_err("empty audio block must fail");
        assert_eq!(
            err,
            MatroskaExportError::MissingAudio {
                frame_index: 0,
                sample_rate: RATE,
            }
        );
        assert_eq!(sink.video_frames_written(), 0);
        assert_eq!(sink.audio_samples_written(), 0);
        assert!(!dest.exists() && dir_entries(&out_dir).is_empty());
        assert!(matches!(
            sink.finish(),
            Err(MatroskaExportError::Aborted(_))
        ));
        assert!(!dest.exists() && dir_entries(&out_dir).is_empty());
    }

    // 1b. Empty audio block on frame 1 via FrameAudioSink::write_frame trait method.
    {
        let out_dir = dir.subdir("empty_frame1_trait");
        let dest = out_dir.join("empty1.mkv");
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(RATE)),
        )
        .expect("create sink");
        FrameAudioSink::write_frame(&mut sink, &dummy_frame_at(0, 0, &black, &silence_1600))
            .expect("frame 0 valid");
        let err = FrameAudioSink::write_frame(
            &mut sink,
            &dummy_frame_at(1, SAMPLES_PER_FRAME as u64, &black, &[]),
        )
        .expect_err("empty audio block on frame 1 must fail");
        assert_eq!(
            err,
            MatroskaExportError::MissingAudio {
                frame_index: 1,
                sample_rate: RATE,
            }
            .to_string()
        );
        assert_eq!(sink.video_frames_written(), 1);
        assert_eq!(sink.audio_samples_written(), SAMPLES_PER_FRAME as u64);
        assert!(!dest.exists() && dir_entries(&out_dir).is_empty());
        assert!(matches!(
            sink.finish(),
            Err(MatroskaExportError::Aborted(_))
        ));
        assert!(!dest.exists() && dir_entries(&out_dir).is_empty());
    }

    // 2. Block size outside floor(rate/fps)..=ceil(rate/fps) for integer and non-integer rate/fps.
    for (tag, fps, rate, expected_min, expected_max, bad_len) in [
        (
            "int_too_short",
            30u32,
            48_000u32,
            1_600usize,
            1_600usize,
            1_599usize,
        ),
        ("int_too_long", 30, 48_000, 1_600, 1_600, 1_601),
        ("frac_too_short", 24, 44_100, 1_837, 1_838, 1_836),
        ("frac_too_long", 24, 44_100, 1_837, 1_838, 1_839),
    ] {
        let out_dir = dir.subdir(tag);
        let dest = out_dir.join(format!("{tag}.mkv"));
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, fps, Some(rate)),
        )
        .expect("create sink");
        let bad_audio = vec![[0.0f32, 0.0]; bad_len];
        let err = sink
            .write_rendered_frame(&dummy_frame_at(0, 0, &black, &bad_audio))
            .expect_err("out-of-range block length must fail");
        assert_eq!(
            err,
            MatroskaExportError::AudioBlockLengthMismatch {
                frame_index: 0,
                expected_min,
                expected_max,
                found: bad_len,
                sample_rate: rate,
                fps,
            },
            "{tag}"
        );
        assert_eq!(sink.video_frames_written(), 0, "{tag}");
        assert_eq!(sink.audio_samples_written(), 0, "{tag}");
        assert!(
            !dest.exists() && dir_entries(&out_dir).is_empty(),
            "{tag}: no destination or staging file may remain"
        );
        assert!(matches!(
            sink.finish(),
            Err(MatroskaExportError::Aborted(_))
        ));
        assert!(!dest.exists() && dir_entries(&out_dir).is_empty(), "{tag}");
    }

    // 3a. Non-zero audio_first_sample on frame 0.
    {
        let out_dir = dir.subdir("offset_nonzero_start");
        let dest = out_dir.join("offset0.mkv");
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(RATE)),
        )
        .expect("create sink");
        let err = sink
            .write_rendered_frame(&dummy_frame_at(0, 1_600, &black, &silence_1600))
            .expect_err("non-zero initial audio_first_sample must fail");
        assert_eq!(
            err,
            MatroskaExportError::AudioSampleOffsetMismatch {
                frame_index: 0,
                expected: 0,
                found: 1_600,
            }
        );
        assert_eq!(sink.video_frames_written(), 0);
        assert_eq!(sink.audio_samples_written(), 0);
        assert!(!dest.exists() && dir_entries(&out_dir).is_empty());
        assert!(matches!(
            sink.finish(),
            Err(MatroskaExportError::Aborted(_))
        ));
        assert!(!dest.exists() && dir_entries(&out_dir).is_empty());
    }

    // 3b. audio_first_sample gap (+1) on frame 1 via write_rendered_frame, and
    // 3c. audio_first_sample overlap (-1) on frame 1 via FrameAudioSink::write_frame.
    for (tag, bad_offset, use_trait) in [
        ("offset_gap", SAMPLES_PER_FRAME as u64 + 1, false),
        ("offset_overlap_trait", SAMPLES_PER_FRAME as u64 - 1, true),
    ] {
        let out_dir = dir.subdir(tag);
        let dest = out_dir.join(format!("{tag}.mkv"));
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS, Some(RATE)),
        )
        .expect("create sink");
        sink.write_rendered_frame(&dummy_frame_at(0, 0, &black, &silence_1600))
            .expect("frame 0 valid");
        let expected = MatroskaExportError::AudioSampleOffsetMismatch {
            frame_index: 1,
            expected: SAMPLES_PER_FRAME as u64,
            found: bad_offset,
        };
        if use_trait {
            let err = FrameAudioSink::write_frame(
                &mut sink,
                &dummy_frame_at(1, bad_offset, &black, &silence_1600),
            )
            .expect_err("discontinuous audio_first_sample must fail");
            assert_eq!(err, expected.to_string(), "{tag}");
        } else {
            let err = sink
                .write_rendered_frame(&dummy_frame_at(1, bad_offset, &black, &silence_1600))
                .expect_err("discontinuous audio_first_sample must fail");
            assert_eq!(err, expected, "{tag}");
        }
        assert_eq!(sink.video_frames_written(), 1, "{tag}");
        assert_eq!(
            sink.audio_samples_written(),
            SAMPLES_PER_FRAME as u64,
            "{tag}"
        );
        assert!(
            !dest.exists() && dir_entries(&out_dir).is_empty(),
            "{tag}: no destination or staging file may remain"
        );
        assert!(matches!(
            sink.finish(),
            Err(MatroskaExportError::Aborted(_))
        ));
        assert!(!dest.exists() && dir_entries(&out_dir).is_empty(), "{tag}");
    }

    // 4. Running-total drift exceeding 1 sample from frames * rate / fps (44_100 Hz @ 24 fps = 1837.5).
    for (tag, block_len, expected_total, use_trait) in [
        ("drift_overshoot", 1_838usize, 3_676u64, false),
        ("drift_undershoot_trait", 1_837usize, 3_674u64, true),
    ] {
        let out_dir = dir.subdir(tag);
        let dest = out_dir.join(format!("{tag}.mkv"));
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, 24, Some(44_100)),
        )
        .expect("create 44.1 kHz @ 24 fps sink");
        let block = vec![[0.0f32, 0.0]; block_len];

        // Frame 0 is valid (1837 or 1838 is in floor(1837.5)..=ceil(1837.5)).
        sink.write_rendered_frame(&dummy_frame_at(0, 0, &black, &block))
            .expect("frame 0 within floor..=ceil");

        // Frame 1 repeats the same ceiling/floor length, drifting outside exact 2 * 44_100 / 24 = 3675.
        let expected = MatroskaExportError::AudioSampleCountMismatch {
            frame_index: 1,
            expected_min: 3_675,
            expected_max: 3_675,
            found: expected_total,
            sample_rate: 44_100,
            fps: 24,
        };
        if use_trait {
            let err = FrameAudioSink::write_frame(
                &mut sink,
                &dummy_frame_at(1, block_len as u64, &black, &block),
            )
            .expect_err("running-total drift must fail");
            assert_eq!(err, expected.to_string(), "{tag}");
        } else {
            let err = sink
                .write_rendered_frame(&dummy_frame_at(1, block_len as u64, &black, &block))
                .expect_err("running-total drift must fail");
            assert_eq!(err, expected, "{tag}");
        }
        assert_eq!(sink.video_frames_written(), 1, "{tag}");
        assert_eq!(sink.audio_samples_written(), block_len as u64, "{tag}");
        assert!(
            !dest.exists() && dir_entries(&out_dir).is_empty(),
            "{tag}: no destination or staging file may remain"
        );
        assert!(matches!(
            sink.finish(),
            Err(MatroskaExportError::Aborted(_))
        ));
        assert!(!dest.exists() && dir_entries(&out_dir).is_empty(), "{tag}");
    }
}

#[test]
fn streams_non_integer_audio_rate_full_and_partial_ranges_to_mkv() {
    const FPS_24: u32 = 24;
    const TPS_24: u64 = 24_000;
    const STEP_24: u64 = TPS_24 / FPS_24 as u64;
    const RATE_44K: u32 = 44_100; // 44_100 / 24 = 1837.5 samples/frame (alternates 1837 and 1838)
    const EDIT_FRAMES: u64 = 6;

    let dir = TempDir::new("non_integer_rate_e2e");
    let clip_24 =
        write_source_mkv_at_fps(&dir.file("clip_24.mkv"), SIZE, FPS_24, BASE_A, SRC_FRAMES);

    let mut tl = NleTimeline::new(TPS_24, u64::from(FPS_24), 2, 8);
    let v1 = tl.add_track("V1").unwrap();
    let a1 = tl.add_track_kind("music", TrackKind::Audio).unwrap();
    tl.add_clip(
        v1,
        ASSET_A,
        0,
        EDIT_FRAMES * STEP_24,
        0,
        u64::from(SRC_FRAMES) * STEP_24,
    )
    .unwrap();
    tl.add_clip(
        a1,
        AUDIO_MUSIC,
        0,
        EDIT_FRAMES * STEP_24,
        0,
        EDIT_FRAMES * STEP_24,
    )
    .unwrap();

    let total_samples = (EDIT_FRAMES * u64::from(RATE_44K) / u64::from(FPS_24)) as usize;
    assert_eq!(total_samples, 11_025);
    let samples: Vec<StereoF32> = (0..total_samples)
        .map(|i| {
            let t = i as f32 / RATE_44K as f32;
            [
                0.4 * (std::f32::consts::TAU * 440.0 * t).sin(),
                -0.35 * (std::f32::consts::TAU * 660.0 * t).cos(),
            ]
        })
        .collect();
    let mut sources = BTreeMap::new();
    sources.insert(AUDIO_MUSIC, Arc::from(samples));
    let mixer =
        AudioMixer::from_timeline(&tl, RATE_44K, &sources, &BTreeMap::new(), &BTreeMap::new())
            .expect("build 44.1 kHz mixer");

    let mut registry =
        ProxyAssetRegistry::new(FileVariantDecoder::new(DecodeLimits::standard_4k()), FPS_24)
            .unwrap();
    registry.declare_from_timeline(&tl).unwrap();
    let mut preview =
        StreamingPreview::new(registry, FPS_24, FULL_SIZE, SIZE, CACHE_BUDGET).unwrap();
    preview
        .relink_file(ASSET_A, ResolutionTier::Proxy720p, &clip_24.path)
        .unwrap();

    let audio_at = |frame: u64| frame * u64::from(RATE_44K) / u64::from(FPS_24);

    // Full 0..6 (11_025 samples), even-length odd-start 1..5 (7_350 samples), and
    // odd-length odd-start 1..4 (5_513 samples == ceil(3 * 44_100 / 24), exercising +1 bound).
    for (tag, range) in [
        ("full_0_6", 0..6u64),
        ("partial_1_5", 1..5u64),
        ("partial_1_4_ceil_bound", 1..4u64),
    ] {
        let out_dir = dir.subdir(tag);
        let dest = out_dir.join(format!("{tag}.mkv"));
        let mut sink = MatroskaStreamSink::create(
            &dest,
            MatroskaExportConfig::new(SIZE.0, SIZE.1, FPS_24, Some(RATE_44K)),
        )
        .expect("create 44.1 kHz @ 24 fps sink");

        let origin = audio_at(range.start);
        let expected_audio_len = audio_at(range.end) - origin;
        let expected_frames = range.end - range.start;

        let render_report = StreamingRenderPipeline::new(ResolutionTier::Proxy720p)
            .with_range(range.clone())
            .render(&tl, &mut preview, Some(&mixer), &mut sink)
            .unwrap_or_else(|e| panic!("{tag}: render failed: {e}"));
        assert_eq!(render_report.frames, expected_frames, "{tag}");
        assert_eq!(render_report.audio_samples, expected_audio_len, "{tag}");

        let export_report = sink
            .finish()
            .unwrap_or_else(|e| panic!("{tag}: finish failed: {e}"));
        assert_eq!(export_report.video_frames, expected_frames, "{tag}");
        assert_eq!(export_report.audio_samples, expected_audio_len, "{tag}");
        assert_eq!(export_report.audio_sample_rate, Some(RATE_44K), "{tag}");
        assert_eq!(
            dir_entries(&out_dir),
            vec![dest.clone()],
            "{tag}: no staging file left behind"
        );

        let (v_backend, v_codec, decoded_yuv) = read_all_video_frames(&dest);
        assert_eq!(v_backend, CodecBackendId::FfmpegRoyaltyFree, "{tag}");
        assert_eq!(v_codec, CodecId::Video(VideoCodec::Ffv1), "{tag}");
        assert_eq!(decoded_yuv.len(), expected_frames as usize, "{tag}");

        let (a_backend, a_codec, a_rate, decoded_pcm) = read_all_stereo_pcm16(&dest);
        assert_eq!(a_backend, CodecBackendId::FfmpegRoyaltyFree, "{tag}");
        assert_eq!(a_codec, CodecId::Audio(AudioCodec::Flac), "{tag}");
        assert_eq!(a_rate, RATE_44K, "{tag}");
        let (expected_pcm, mix_stats) = mixer.mix_pcm16(origin, expected_audio_len as usize);
        assert_eq!(mix_stats.clipped, 0, "{tag}");
        assert_eq!(mix_stats.non_finite, 0, "{tag}");
        assert_eq!(
            decoded_pcm, expected_pcm,
            "{tag}: decoded 44.1 kHz FLAC PCM16 must match mixer exactly"
        );
    }
}
