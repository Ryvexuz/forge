//! IW4-F: bounded-memory UHD streaming render into the staged LGPL ffmpeg
//! movie sink, with chunked progress, cooperative cancel and atomic publish.

// IW4-wire declares these in `media_delivery/mod.rs`; until then they compile
// here. Entry points kept for IW4-J are not all exercised by this test.
#[allow(dead_code)]
#[path = "../src/media_delivery/movie_sink.rs"]
mod movie_sink_under_test;
#[allow(dead_code)]
#[path = "../src/media_delivery/render_4k.rs"]
mod render_4k_under_test;

use movie_sink_under_test::{
    MOVIE_STAGING_SUFFIX, MovieAudioCodec, MovieSink, MovieSinkConfig, MovieSinkError,
};
use nle::{
    AudioMixer, Fade, FrameSource, MixClip, MixTrack, NleTimeline, RenderedFrame, StereoF32,
    TrackKind,
};
use render_4k_under_test::{
    Render4kConfig, Render4kError, Render4kJob, RenderProgress, UHD_4K, UHD_FRAME_BYTES,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::Ordering},
};

const FPS: u64 = 24;
/// 48 kHz * 25: a frame is 50 000 ticks and a sample is 25 ticks.
const TPS: u64 = 1_200_000;
const STEP: u64 = TPS / FPS;
const RATE: u32 = 48_000;

/// Fresh empty scratch directory, removed by `Drop`.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "forge-iw4f-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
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

fn ffmpeg() -> PathBuf {
    desktop_studio::resolve_studio_ffmpeg()
        .expect("staged LGPL ffmpeg is required for the 4K delivery test")
}

/// Synthetic UHD media: every source frame has its own colour and a moving bar,
/// so consecutive pictures differ and every frame is a cache miss.
struct Synthetic {
    frames: BTreeMap<u32, u64>,
    decodes: u64,
    largest: usize,
}

impl FrameSource for Synthetic {
    fn frame_count(&self, asset_id: u32) -> Option<u64> {
        self.frames.get(&asset_id).copied()
    }

    fn decode(&mut self, asset: u32, frame: u64, w: u32, h: u32) -> Result<Vec<u8>, String> {
        self.decodes += 1;
        let base = [
            (40 + frame * 9 % 180) as u8,
            (asset * 70 % 256) as u8,
            (200 - frame * 3 % 150) as u8,
            255,
        ];
        let bar = (frame as usize * 64) % w as usize;
        let mut row = base.repeat(w as usize);
        for px in row.as_chunks_mut::<4>().0.iter_mut().skip(bar).take(48) {
            px.copy_from_slice(&[250, 250, 250, 255]);
        }
        let picture = row.repeat(h as usize);
        self.largest = self.largest.max(picture.len());
        Ok(picture)
    }
}

/// Two 24-frame shots over one sine-wave audio clip; 48 frames in total.
fn edit() -> (NleTimeline, AudioMixer, Synthetic) {
    let mut tl = NleTimeline::new(TPS, FPS, 4, 8);
    let v = tl.add_track("V1").unwrap();
    let a = tl.add_track_kind("mix", TrackKind::Audio).unwrap();
    tl.add_clip(v, 1, 0, 24 * STEP, 0, 24 * STEP).unwrap();
    tl.add_clip(v, 2, 24 * STEP, 24 * STEP, 0, 24 * STEP)
        .unwrap();
    tl.add_clip(a, 100, 0, 48 * STEP, 0, 48 * STEP).unwrap();
    let samples = 48 * RATE as usize / FPS as usize;
    let tone: Vec<StereoF32> = (0..samples)
        .map(|i| {
            let s = (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.25;
            [s, s]
        })
        .collect();
    let mut mixer = AudioMixer::new(RATE).unwrap();
    let track = mixer.add_track(MixTrack::default()).unwrap();
    mixer
        .add_clip(MixClip {
            track,
            start: 0,
            source_in: 0,
            frames: samples as u64,
            gain_db: 0.0,
            fade_in: Fade::NONE,
            fade_out: Fade::NONE,
            source: Arc::from(tone),
        })
        .unwrap();
    let source = Synthetic {
        frames: BTreeMap::from([(1, 24), (2, 24)]),
        decodes: 0,
        largest: 0,
    };
    (tl, mixer, source)
}

/// `key=value` lines of ffprobe's default writer for `-select_streams kind`.
fn probe(movie: &Path, kind: &str, entries: &str) -> Option<BTreeMap<String, String>> {
    let ffprobe = ffmpeg().with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    if !ffprobe.is_file() {
        return None;
    }
    let out = Command::new(ffprobe)
        .args(["-v", "error", "-count_frames", "-select_streams", kind])
        .args([
            "-show_entries",
            entries,
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(movie)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ffprobe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

fn assert_iso_bmff(bytes: &[u8], brand_hint: &str) {
    assert!(
        bytes.len() > 1024,
        "movie is too small: {} bytes",
        bytes.len()
    );
    assert_eq!(
        &bytes[4..8],
        b"ftyp",
        "{brand_hint}: missing ISO-BMFF ftyp box"
    );
}

#[test]
fn uhd_chunked_render_streams_a_playable_movie_in_bounded_memory() {
    let scratch = Scratch::new("render");
    let out = scratch.0.join("reel_4k.mp4");
    let (tl, mixer, source) = edit();
    let config = Render4kConfig::new(24)
        .with_cache_frames(2)
        .with_progress_chunk(8);
    let budget = config.cache_budget_bytes;
    let sink = MovieSink::create(&out, MovieSinkConfig::uhd_4k(24, Some(RATE))).unwrap();
    let job = Render4kJob::new(config)
        .unwrap()
        .with_byte_meter(sink.byte_meter());
    let mut preview = job.preview(source).unwrap();
    assert_eq!(job.total_frames(&tl).unwrap(), 48);

    let mut reports: Vec<RenderProgress> = Vec::new();
    let mut staged_seen = false;
    let outcome = job
        .run(
            &tl,
            &mut preview,
            Some(&mixer),
            sink,
            &mut |p| {
                staged_seen |= scratch
                    .entries()
                    .iter()
                    .any(|n| n.ends_with(MOVIE_STAGING_SUFFIX));
                assert!(!out.exists(), "nothing is published before finish");
                reports.push(*p);
            },
            MovieSink::finish,
        )
        .unwrap();

    // Chunked progress: every 8 frames, strictly increasing, ending at 100 %.
    let frames: Vec<u64> = reports.iter().map(|p| p.frame).collect();
    assert_eq!(frames, [8, 16, 24, 32, 40, 48]);
    for pair in reports.windows(2) {
        assert!(pair[1].percent > pair[0].percent);
        assert!(pair[1].bytes_written >= pair[0].bytes_written);
        assert!(pair[1].elapsed_ms >= pair[0].elapsed_ms);
    }
    let last = reports.last().unwrap();
    assert_eq!(
        (last.frame, last.total_frames, last.percent),
        (48, 48, 100.0)
    );
    assert!(last.bytes_written > 0, "byte meter tracks staged output");
    assert!(staged_seen, "frames were staged in a sibling temp file");
    assert_eq!(outcome.report.progress_reports, 6);

    // Bounded memory: 48 distinct UHD pictures went through a two-frame cache.
    let r = outcome.report.render;
    assert_eq!((r.width, r.height), UHD_4K);
    assert_eq!(r.frames, 48);
    assert_eq!(r.cache_budget_bytes, 2 * UHD_FRAME_BYTES);
    assert!(
        r.peak_cache_bytes <= budget,
        "{} > {budget}",
        r.peak_cache_bytes
    );
    assert!(r.cache_evictions >= 46, "evictions {}", r.cache_evictions);
    assert_eq!(r.cache_misses, 48);
    assert_eq!(preview.source_mut().decodes, 48);
    assert_eq!(preview.source_mut().largest, UHD_FRAME_BYTES);
    assert_eq!(r.audio_samples, 48 * u64::from(RATE) / FPS);

    // Published atomically; no staging left behind.
    let movie = outcome.output;
    assert_eq!(movie.path, out);
    assert_eq!((movie.frames, movie.audio_samples), (48, 96_000));
    assert_eq!(scratch.entries(), ["reel_4k.mp4"]);
    let bytes = fs::read(&out).unwrap();
    assert_eq!(bytes.len() as u64, movie.bytes);
    assert_eq!(outcome.report.bytes_written, movie.bytes);
    assert_iso_bmff(&bytes, "mp4");

    // Playable: every frame decodes at 3840x2160 and the AAC track spans 2 s.
    if let Some(v) = probe(
        &out,
        "v:0",
        "stream=codec_name,width,height,pix_fmt,nb_read_frames,color_space",
    ) {
        assert_eq!(v["codec_name"], "h264");
        assert_eq!(
            (v["width"].as_str(), v["height"].as_str()),
            ("3840", "2160")
        );
        assert_eq!(v["pix_fmt"], "yuv420p");
        assert_eq!(v["color_space"], "bt709");
        assert_eq!(v["nb_read_frames"], "48");
        let a = probe(
            &out,
            "a:0",
            "stream=codec_name,sample_rate,channels,duration",
        )
        .unwrap();
        assert_eq!(a["codec_name"], "aac");
        assert_eq!(a["sample_rate"], "48000");
        assert_eq!(a["channels"], "2");
        let secs: f64 = a["duration"].parse().unwrap();
        assert!((secs - 2.0).abs() < 0.05, "audio duration {secs}");
    }
}

#[test]
fn mid_render_cancel_removes_staging_and_keeps_previous_deliverable() {
    let scratch = Scratch::new("cancel");
    let out = scratch.0.join("deliverable.mp4");
    let previous: Vec<u8> = (0..64 * 1024u32).map(|i| (i * 31 % 251) as u8).collect();
    fs::write(&out, &previous).unwrap();

    let (tl, mixer, source) = edit();
    let sink = MovieSink::create(&out, MovieSinkConfig::uhd_4k(24, Some(RATE))).unwrap();
    let staging = sink.staging_paths();
    assert_eq!(staging.len(), 3, "video, audio spool and mux stage");
    assert!(
        staging
            .iter()
            .all(|p| p.exists() && p.parent() == out.parent())
    );
    let job = Render4kJob::new(
        Render4kConfig::new(24)
            .with_cache_frames(2)
            .with_progress_chunk(5),
    )
    .unwrap()
    .with_byte_meter(sink.byte_meter());
    let token = job.cancel_token();
    let mut preview = job.preview(source).unwrap();
    let mut seen = Vec::new();
    let mut finished = false;
    let result = job.run(
        &tl,
        &mut preview,
        Some(&mixer),
        sink,
        &mut |p| {
            seen.push(p.frame);
            assert!(p.bytes_written > 0);
            // A user hits Cancel from the progress UI after ten frames.
            if p.frame >= 10 {
                token.store(true, Ordering::Release);
            }
        },
        |s| {
            finished = true;
            MovieSink::finish(s)
        },
    );

    assert_eq!(
        result.unwrap_err(),
        Render4kError::Cancelled {
            frames_rendered: 10
        }
    );
    assert!(!finished, "a cancelled render never publishes");
    assert_eq!(seen, [5, 10]);
    assert_eq!(
        preview.source_mut().decodes,
        11,
        "stopped at the next frame"
    );
    assert!(staging.iter().all(|p| !p.exists()));
    assert_eq!(scratch.entries(), ["deliverable.mp4"], "zero partial files");
    assert_eq!(
        fs::read(&out).unwrap(),
        previous,
        "previous deliverable intact"
    );

    // A token already set refuses to start and creates nothing.
    let sink = MovieSink::create(&out, MovieSinkConfig::uhd_4k(24, Some(RATE))).unwrap();
    let (tl, mixer, source) = edit();
    let mut preview = job.preview(source).unwrap();
    let err = job
        .run(
            &tl,
            &mut preview,
            Some(&mixer),
            sink,
            &mut |_| {},
            MovieSink::finish,
        )
        .unwrap_err();
    assert_eq!(err, Render4kError::Cancelled { frames_rendered: 0 });
    assert_eq!(scratch.entries(), ["deliverable.mp4"]);
    assert_eq!(fs::read(&out).unwrap(), previous);
}

fn frame<'a>(index: u64, rgba: &'a [u8], audio: &'a [StereoF32], first: u64) -> RenderedFrame<'a> {
    RenderedFrame {
        index,
        tick: index * STEP,
        width: 640,
        height: 360,
        rgba,
        incoming: None,
        outgoing: None,
        transition: None,
        audio_first_sample: first,
        audio,
    }
}

#[test]
fn sink_errors_clean_up_and_pcm_mov_publishes_exact_audio() {
    let scratch = Scratch::new("sink");
    let out = scratch.0.join("cut.mov");
    fs::write(&out, b"older cut").unwrap();
    let ff = ffmpeg();
    let config = MovieSinkConfig {
        width: 640,
        height: 360,
        ..MovieSinkConfig::uhd_4k(24, Some(RATE))
    }
    .with_audio_codec(MovieAudioCodec::Pcm16)
    .with_video_bitrate_kbps(2_000);
    let rgba = [30u8, 60, 90, 255].repeat(640 * 360);
    let block = vec![[0.5f32, -0.5]; 2_000];

    // An audio block at the wrong rate is a stream error; dropping cleans up.
    let mut sink = MovieSink::create_with_ffmpeg(&ff, &out, config).unwrap();
    let err = sink
        .push_frame(&frame(0, &rgba, &block[..1_000], 0))
        .unwrap_err();
    assert!(matches!(err, MovieSinkError::Stream(_)), "{err}");
    sink.abort();
    assert_eq!(scratch.entries(), ["cut.mov"]);
    assert_eq!(fs::read(&out).unwrap(), b"older cut");

    // A wrong-size picture is refused as well.
    let mut sink = MovieSink::create_with_ffmpeg(&ff, &out, config).unwrap();
    assert!(sink.push_frame(&frame(0, &rgba[..4], &block, 0)).is_err());
    drop(sink);
    assert_eq!(scratch.entries(), ["cut.mov"]);

    // Twelve good frames replace the old cut atomically, with exact PCM audio.
    let mut sink = MovieSink::create_with_ffmpeg(&ff, &out, config).unwrap();
    for i in 0..12 {
        sink.push_frame(&frame(i, &rgba, &block, i * 2_000))
            .unwrap();
    }
    let report = sink.finish().unwrap();
    assert_eq!((report.frames, report.audio_samples), (12, 24_000));
    assert_eq!(report.container, "mov");
    assert_eq!(scratch.entries(), ["cut.mov"]);
    let bytes = fs::read(&out).unwrap();
    assert_eq!(bytes.len() as u64, report.bytes);
    assert_iso_bmff(&bytes, "mov");
    if let Some(a) = probe(&out, "a:0", "stream=codec_name,nb_read_frames,duration_ts") {
        assert_eq!(a["codec_name"], "pcm_s16le");
        assert_eq!(a["duration_ts"], "24000");
        let v = probe(&out, "v:0", "stream=codec_name,nb_read_frames").unwrap();
        assert_eq!(
            (v["codec_name"].as_str(), v["nb_read_frames"].as_str()),
            ("h264", "12")
        );
    }

    // A missing output directory is a config error that stages nothing.
    let err =
        MovieSink::create_with_ffmpeg(&ff, &scratch.0.join("no/such/dir.mp4"), config).unwrap_err();
    assert!(matches!(err, MovieSinkError::Config(_)), "{err}");
    assert_eq!(scratch.entries(), ["cut.mov"]);
}
