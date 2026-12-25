//! IW4-F: bounded-memory UHD streaming render into the staged LGPL ffmpeg
//! movie sink, with chunked progress, cooperative cancel and atomic publish.

use desktop_studio::media_delivery::{
    movie_sink as movie_sink_under_test, render_4k as render_4k_under_test,
};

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
    edit_at(RATE)
}

/// [`edit`] with its audio mixed at `rate`.
fn edit_at(rate: u32) -> (NleTimeline, AudioMixer, Synthetic) {
    let mut tl = NleTimeline::new(TPS, FPS, 4, 8);
    let v = tl.add_track("V1").unwrap();
    let a = tl.add_track_kind("mix", TrackKind::Audio).unwrap();
    tl.add_clip(v, 1, 0, 24 * STEP, 0, 24 * STEP).unwrap();
    tl.add_clip(v, 2, 24 * STEP, 24 * STEP, 0, 24 * STEP)
        .unwrap();
    tl.add_clip(a, 100, 0, 48 * STEP, 0, 48 * STEP).unwrap();
    let samples = 48 * rate as usize / FPS as usize;
    let tone: Vec<StereoF32> = (0..samples)
        .map(|i| {
            let s = (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.25;
            [s, s]
        })
        .collect();
    let mut mixer = AudioMixer::new(rate).unwrap();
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
/// The staged ffmpeg ships ffprobe beside it; a missing one fails the test.
fn probe(movie: &Path, kind: &str, entries: &str) -> BTreeMap<String, String> {
    let ffprobe = ffmpeg().with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    assert!(
        ffprobe.is_file(),
        "staged ffprobe is required next to ffmpeg: {}",
        ffprobe.display()
    );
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
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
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

/// The movie index (`moov`) must precede the media (`mdat`) so playback can
/// start before the whole file has arrived.
fn assert_index_first(bytes: &[u8]) {
    let mut boxes = Vec::new();
    let mut at = 0usize;
    while let Some(header) = bytes.get(at..at + 8) {
        let kind: [u8; 4] = header[4..].try_into().unwrap();
        let size = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
            1 => u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()),
            size => u64::from(size),
        };
        assert!(size >= 8, "bad box size {size} at byte {at}");
        boxes.push(kind);
        at += usize::try_from(size).unwrap();
    }
    assert_eq!(at, bytes.len(), "boxes do not cover the file");
    let position = |kind: &[u8; 4]| boxes.iter().position(|b| b == kind);
    let (moov, mdat) = (position(b"moov"), position(b"mdat"));
    assert!(
        moov.is_some() && mdat.is_some() && moov < mdat,
        "moov at {moov:?}, mdat at {mdat:?}"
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
    assert_index_first(&bytes);

    // Playable: every frame decodes at 3840x2160 and the AAC track spans 2 s.
    let v = probe(
        &out,
        "v:0",
        "stream=codec_name,width,height,pix_fmt,nb_read_frames,color_space",
    );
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
    );
    assert_eq!(a["codec_name"], "aac");
    assert_eq!(a["sample_rate"], "48000");
    assert_eq!(a["channels"], "2");
    let secs: f64 = a["duration"].parse().unwrap();
    assert!((secs - 2.0).abs() < 0.05, "audio duration {secs}");
}

#[test]
fn ranged_render_off_frame_zero_publishes_aligned_audio() {
    // 44.1 kHz at 24 fps is 1837.5 samples a frame, so timeline frame 1 carries
    // 1838 samples while a render from frame 0 would start with 1837.
    const RATE_44K: u32 = 44_100;
    let scratch = Scratch::new("range");
    let out = scratch.0.join("trim_4k.mp4");
    let (tl, mixer, source) = edit_at(RATE_44K);
    let sink = MovieSink::create(&out, MovieSinkConfig::uhd_4k(24, Some(RATE_44K))).unwrap();
    let job = Render4kJob::new(
        Render4kConfig::new(24)
            .with_cache_frames(2)
            .with_range(1..13),
    )
    .unwrap()
    .with_byte_meter(sink.byte_meter());
    let mut preview = job.preview(source).unwrap();
    assert_eq!(job.total_frames(&tl).unwrap(), 12);
    let outcome = job
        .run(
            &tl,
            &mut preview,
            Some(&mixer),
            sink,
            &mut |_| {},
            MovieSink::finish,
        )
        .unwrap();

    // floor(13 * 1837.5) - floor(1 * 1837.5) = 23887 - 1837.
    let expected = 23_887 - 1_837;
    assert_eq!(outcome.report.render.frames, 12);
    assert_eq!(outcome.report.render.audio_samples, expected);
    let movie = outcome.output;
    assert_eq!((movie.frames, movie.audio_samples), (12, expected));
    assert_eq!(scratch.entries(), ["trim_4k.mp4"]);
    let v = probe(&out, "v:0", "stream=codec_name,nb_read_frames");
    assert_eq!(
        (v["codec_name"].as_str(), v["nb_read_frames"].as_str()),
        ("h264", "12")
    );
    let a = probe(&out, "a:0", "stream=codec_name,sample_rate");
    assert_eq!(
        (a["codec_name"].as_str(), a["sample_rate"].as_str()),
        ("aac", "44100")
    );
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
    assert_index_first(&bytes);
    let a = probe(&out, "a:0", "stream=codec_name,nb_read_frames,duration_ts");
    assert_eq!(a["codec_name"], "pcm_s16le");
    assert_eq!(a["duration_ts"], "24000");
    let v = probe(&out, "v:0", "stream=codec_name,nb_read_frames");
    assert_eq!(
        (v["codec_name"].as_str(), v["nb_read_frames"].as_str()),
        ("h264", "12")
    );

    // At 1837.5 samples a frame either 1837 or 1838 may start a ranged render,
    // but the running total may never drift by a whole sample.
    let config_44k = MovieSinkConfig {
        audio_sample_rate: Some(44_100),
        ..config
    };
    let long = vec![[0.25f32, -0.25]; 1_838];
    let mut sink = MovieSink::create_with_ffmpeg(&ff, &out, config_44k).unwrap();
    sink.push_frame(&frame(0, &rgba, &long, 0)).unwrap();
    let err = sink.push_frame(&frame(1, &rgba, &long, 1_838)).unwrap_err();
    assert!(matches!(err, MovieSinkError::Stream(_)), "{err}");
    drop(sink);
    assert_eq!(scratch.entries(), ["cut.mov"]);

    // A missing output directory is a config error that stages nothing.
    let err =
        MovieSink::create_with_ffmpeg(&ff, &scratch.0.join("no/such/dir.mp4"), config).unwrap_err();
    assert!(matches!(err, MovieSinkError::Config(_)), "{err}");
    assert_eq!(scratch.entries(), ["cut.mov"]);
}

#[cfg(unix)]
#[test]
fn output_paths_with_parent_components_or_symlinked_dirs_are_refused() {
    let scratch = Scratch::new("paths");
    let elsewhere = Scratch::new("paths-target");
    let real = scratch.0.join("real");
    fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&elsewhere.0, scratch.0.join("link")).unwrap();
    let ff = ffmpeg();
    let config = MovieSinkConfig {
        width: 640,
        height: 360,
        ..MovieSinkConfig::uhd_4k(24, Some(RATE))
    };
    let refused = [
        // `..` even when it resolves back into a real directory.
        real.join("..").join("real").join("a.mp4"),
        // Symlinked parent.
        scratch.0.join("link").join("a.mp4"),
        // Symlinked ancestor.
        scratch.0.join("link").join("sub").join("a.mp4"),
        // Directory at the output path.
        real.clone(),
    ];
    fs::create_dir(elsewhere.0.join("sub")).unwrap();
    for path in refused {
        let err = MovieSink::create_with_ffmpeg(&ff, &path, config).unwrap_err();
        assert!(
            matches!(err, MovieSinkError::Config(_)),
            "{}: {err}",
            path.display()
        );
    }
    assert_eq!(scratch.entries(), ["link", "real"]);
    assert!(fs::read_dir(&real).unwrap().next().is_none());
    assert_eq!(elsewhere.entries(), ["sub"]);
    assert!(
        fs::read_dir(elsewhere.0.join("sub"))
            .unwrap()
            .next()
            .is_none()
    );

    // The real directory is still accepted and the sink stages inside it.
    let sink = MovieSink::create_with_ffmpeg(&ff, &real.join("a.mp4"), config).unwrap();
    assert!(
        sink.staging_paths()
            .iter()
            .all(|p| p.parent() == Some(real.as_path()))
    );
    drop(sink);
    assert!(fs::read_dir(&real).unwrap().next().is_none());
}

fn staging_path_for(paths: &[PathBuf], role: &str) -> PathBuf {
    let suffix = format!(".{role}{MOVIE_STAGING_SUFFIX}");
    paths
        .iter()
        .find(|p| p.to_string_lossy().ends_with(&suffix))
        .unwrap_or_else(|| panic!("missing {role} staging path in {paths:?}"))
        .clone()
}

fn small_movie_config(audio_sample_rate: Option<u32>) -> MovieSinkConfig {
    MovieSinkConfig {
        width: 640,
        height: 360,
        ..MovieSinkConfig::uhd_4k(24, audio_sample_rate)
    }
    .with_video_bitrate_kbps(1_000)
}

#[test]
fn abort_preserves_substituted_staging_files() {
    let scratch = Scratch::new("abort-sub");
    let held = Scratch::new("abort-sub-held");
    let out = scratch.0.join("cut.mp4");
    fs::write(&out, b"keep deliverable").unwrap();
    let ff = ffmpeg();
    let rgba = [40u8, 80, 120, 255].repeat(640 * 360);
    let block = vec![[0.25f32, -0.25]; 2_000];

    let mut sink =
        MovieSink::create_with_ffmpeg(&ff, &out, small_movie_config(Some(RATE))).unwrap();
    sink.push_frame(&frame(0, &rgba, &block, 0)).unwrap();
    let staging = sink.staging_paths();
    assert_eq!(staging.len(), 3);
    for (idx, path) in staging.iter().enumerate() {
        let moved = held.0.join(format!("orig-{idx}"));
        fs::rename(path, &moved).unwrap();
        fs::write(path, format!("foreign-{idx}")).unwrap();
    }
    sink.abort();

    assert_eq!(fs::read(&out).unwrap(), b"keep deliverable");
    for (idx, path) in staging.iter().enumerate() {
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            format!("foreign-{idx}"),
            "abort deleted or overwrote {}",
            path.display()
        );
        assert!(held.0.join(format!("orig-{idx}")).is_file());
    }
}

#[test]
fn finish_refuses_substituted_staging_files_without_overwriting_or_deleting() {
    let ff = ffmpeg();
    let rgba = [20u8, 100, 160, 255].repeat(640 * 360);
    let block = vec![[0.25f32, -0.25]; 2_000];

    for role in ["video", "audio", "movie"] {
        let scratch = Scratch::new(&format!("fin-sub-{role}"));
        let held = Scratch::new(&format!("fin-sub-held-{role}"));
        let out = scratch.0.join("cut.mp4");
        fs::write(&out, b"keep deliverable").unwrap();
        let mut sink =
            MovieSink::create_with_ffmpeg(&ff, &out, small_movie_config(Some(RATE))).unwrap();
        sink.push_frame(&frame(0, &rgba, &block, 0)).unwrap();
        sink.push_frame(&frame(1, &rgba, &block, 2_000)).unwrap();
        let staging = sink.staging_paths();
        let target = staging_path_for(&staging, role);
        let sentinel = format!("foreign-{role}-replacement");
        fs::rename(&target, held.0.join(role)).unwrap();
        fs::write(&target, &sentinel).unwrap();

        let err = sink.finish().unwrap_err();
        assert!(matches!(err, MovieSinkError::Io(_)), "{role}: {err}");
        assert_eq!(fs::read(&out).unwrap(), b"keep deliverable");
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            sentinel,
            "{role}: replacement was overwritten or deleted"
        );
        for other in staging.iter().filter(|p| *p != &target) {
            assert!(
                !other.exists(),
                "{role}: unsubstituted staging file left behind: {}",
                other.display()
            );
        }
        assert!(held.0.join(role).is_file());
    }
}

#[test]
fn finish_refuses_substituted_video_only_stage_and_publishes_clean_video_only() {
    let scratch = Scratch::new("video-only");
    let held = Scratch::new("video-only-held");
    let out = scratch.0.join("silent.mp4");
    fs::write(&out, b"keep video").unwrap();
    let ff = ffmpeg();
    let config = small_movie_config(None);
    let rgba = [10u8, 180, 90, 255].repeat(640 * 360);

    let mut sink = MovieSink::create_with_ffmpeg(&ff, &out, config).unwrap();
    sink.push_frame(&frame(0, &rgba, &[], 0)).unwrap();
    sink.push_frame(&frame(1, &rgba, &[], 0)).unwrap();
    let staging = sink.staging_paths();
    assert_eq!(staging.len(), 1);
    let video = &staging[0];
    fs::rename(video, held.0.join("video")).unwrap();
    fs::write(video, b"not our video").unwrap();

    let err = sink.finish().unwrap_err();
    assert!(matches!(err, MovieSinkError::Io(_)), "{err}");
    assert_eq!(fs::read(&out).unwrap(), b"keep video");
    assert_eq!(fs::read(video).unwrap(), b"not our video");
    fs::remove_file(video).unwrap();

    // Control: untouched video-only sink publishes cleanly through fd:.
    let mut sink = MovieSink::create_with_ffmpeg(&ff, &out, config).unwrap();
    sink.push_frame(&frame(0, &rgba, &[], 0)).unwrap();
    sink.push_frame(&frame(1, &rgba, &[], 0)).unwrap();
    let report = sink.finish().unwrap();
    assert_eq!((report.frames, report.audio_samples), (2, 0));
    assert_eq!(scratch.entries(), ["silent.mp4"]);
    let bytes = fs::read(&out).unwrap();
    assert_eq!(bytes.len() as u64, report.bytes);
    assert_iso_bmff(&bytes, "mp4");
    let v = probe(&out, "v:0", "stream=codec_name,nb_read_frames");
    assert_eq!(
        (v["codec_name"].as_str(), v["nb_read_frames"].as_str()),
        ("h264", "2")
    );
}

#[cfg(unix)]
#[test]
fn finish_and_abort_preserve_symlinks_and_targets() {
    let ff = ffmpeg();
    let rgba = [90u8, 50, 200, 255].repeat(640 * 360);
    let block = vec![[0.25f32, -0.25]; 2_000];

    for (role, do_finish) in [
        ("video", false),
        ("audio", false),
        ("movie", false),
        ("video", true),
        ("audio", true),
        ("movie", true),
    ] {
        let scratch = Scratch::new(&format!("sym-{role}-{do_finish}"));
        let held = Scratch::new(&format!("sym-held-{role}-{do_finish}"));
        let out = scratch.0.join("cut.mp4");
        fs::write(&out, b"keep deliverable").unwrap();
        let victim = held.0.join("victim.bin");
        let sentinel = format!("victim-bytes-{role}-{do_finish}");
        fs::write(&victim, &sentinel).unwrap();

        let mut sink =
            MovieSink::create_with_ffmpeg(&ff, &out, small_movie_config(Some(RATE))).unwrap();
        sink.push_frame(&frame(0, &rgba, &block, 0)).unwrap();
        let staging = sink.staging_paths();
        let target = staging_path_for(&staging, role);
        fs::rename(&target, held.0.join(role)).unwrap();
        std::os::unix::fs::symlink(&victim, &target).unwrap();
        // Keep encoding/spooling after the symlink is in place to prove the
        // encoder and audio spool never write through the substituted path.
        sink.push_frame(&frame(1, &rgba, &block, 2_000)).unwrap();

        if do_finish {
            let err = sink.finish().unwrap_err();
            assert!(matches!(err, MovieSinkError::Io(_)), "{role}: {err}");
        } else {
            sink.abort();
        }
        assert_eq!(fs::read(&out).unwrap(), b"keep deliverable");
        assert!(
            fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink(),
            "{role} ({do_finish}): symlink was removed"
        );
        assert_eq!(
            fs::read_to_string(&victim).unwrap(),
            sentinel,
            "{role} ({do_finish}): symlink target was overwritten"
        );
        for other in staging.iter().filter(|p| *p != &target) {
            assert!(
                !other.exists(),
                "{role} ({do_finish}): unsubstituted staging file left behind: {}",
                other.display()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn replaced_parent_directory_blocks_publish_and_cleanup() {
    let ff = ffmpeg();
    let rgba = [120u8, 60, 30, 255].repeat(640 * 360);
    let block = vec![[0.25f32, -0.25]; 2_000];

    for do_finish in [false, true] {
        let scratch = Scratch::new(&format!("parent-swap-{do_finish}"));
        let dir = scratch.0.join("out");
        let old = scratch.0.join("old");
        fs::create_dir(&dir).unwrap();
        let out = dir.join("cut.mp4");

        let mut sink =
            MovieSink::create_with_ffmpeg(&ff, &out, small_movie_config(Some(RATE))).unwrap();
        sink.push_frame(&frame(0, &rgba, &block, 0)).unwrap();
        sink.push_frame(&frame(1, &rgba, &block, 2_000)).unwrap();
        let staging = sink.staging_paths();

        fs::rename(&dir, &old).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(&out, b"new folder output").unwrap();
        for (idx, path) in staging.iter().enumerate() {
            fs::write(path, format!("new-folder-sentinel-{idx}")).unwrap();
        }

        if do_finish {
            let err = sink.finish().unwrap_err();
            assert!(matches!(err, MovieSinkError::Io(_)), "{err}");
        } else {
            sink.abort();
        }
        assert_eq!(fs::read(&out).unwrap(), b"new folder output");
        for (idx, path) in staging.iter().enumerate() {
            let leaf = path.file_name().unwrap();
            assert_eq!(
                fs::read_to_string(path).unwrap(),
                format!("new-folder-sentinel-{idx}")
            );
            assert!(old.join(leaf).is_file());
        }
    }
}

/// The staged file revisions must catch writes into the owned inode itself. A
/// wrapper around the real ffmpeg appends to a staged input once the mux has
/// read it, which is after its revision was captured.
#[cfg(unix)]
#[test]
fn finish_refuses_staged_inputs_modified_in_place_during_mux() {
    use std::os::unix::fs::MetadataExt;

    let real = ffmpeg();
    let rgba = [70u8, 140, 210, 255].repeat(640 * 360);
    let block = vec![[0.25f32, -0.25]; 2_000];

    for role in ["video", "audio"] {
        let scratch = Scratch::new(&format!("inplace-{role}"));
        let tools = Scratch::new(&format!("inplace-tools-{role}"));
        let out = scratch.0.join("cut.mp4");
        fs::write(&out, b"keep deliverable").unwrap();
        let wrapper = tools.0.join("ffmpeg");
        // Only the mux pass names the video stage; the audio stage is its
        // sibling with the next reservation number, so match it by glob.
        let script = format!(
            "#!/bin/sh\n\
             video=\n\
             for a in \"$@\"; do case \"$a\" in *.video.tmp) video=$a ;; esac; done\n\
             '{real}' \"$@\" || exit\n\
             [ -n \"$video\" ] || exit 0\n\
             if [ {role} = video ]; then target=$video\n\
             else target=$(echo \"${{video%/*}}\"/.*.audio.tmp); fi\n\
             printf tampered >> \"$target\" && : > '{marker}'\n",
            real = real.display(),
            marker = tools.0.join("tampered").display(),
        );
        // Written by a child process so this multi-threaded test binary never
        // holds a write handle to the executable (ETXTBSY).
        assert!(
            Command::new("sh")
                .args(["-c", "printf %s \"$2\" > \"$1\" && chmod +x \"$1\"", "sh"])
                .arg(&wrapper)
                .arg(&script)
                .status()
                .unwrap()
                .success()
        );

        let mut sink =
            MovieSink::create_with_ffmpeg(&wrapper, &out, small_movie_config(Some(RATE))).unwrap();
        sink.push_frame(&frame(0, &rgba, &block, 0)).unwrap();
        sink.push_frame(&frame(1, &rgba, &block, 2_000)).unwrap();
        let target = staging_path_for(&sink.staging_paths(), role);
        let inode = fs::metadata(&target).unwrap().ino();
        // A second link keeps the inode observable after cleanup.
        let kept = tools.0.join("kept");
        fs::hard_link(&target, &kept).unwrap();

        let err = sink.finish().unwrap_err();
        assert!(matches!(err, MovieSinkError::Io(_)), "{role}: {err}");
        assert!(
            tools.0.join("tampered").is_file(),
            "{role}: wrapper never ran"
        );
        assert_eq!(fs::metadata(&kept).unwrap().ino(), inode);
        assert!(fs::read(&kept).unwrap().ends_with(b"tampered"), "{role}");
        assert_eq!(fs::read(&out).unwrap(), b"keep deliverable");
        assert_eq!(scratch.entries(), ["cut.mp4"], "{role}");
    }
}

/// The audio spool is still unflushed here, so growing it in place must be
/// caught by the length check rather than muxed into the movie.
#[test]
fn finish_refuses_audio_spool_grown_in_place() {
    let scratch = Scratch::new("grown-spool");
    let out = scratch.0.join("cut.mp4");
    fs::write(&out, b"keep deliverable").unwrap();
    let ff = ffmpeg();
    let rgba = [30u8, 30, 90, 255].repeat(640 * 360);
    let block = vec![[0.25f32, -0.25]; 2_000];

    let mut sink =
        MovieSink::create_with_ffmpeg(&ff, &out, small_movie_config(Some(RATE))).unwrap();
    sink.push_frame(&frame(0, &rgba, &block, 0)).unwrap();
    let spool = staging_path_for(&sink.staging_paths(), "audio");
    // Two 16-bit channels of one 2000-sample block are 8000 bytes.
    fs::OpenOptions::new()
        .write(true)
        .open(&spool)
        .unwrap()
        .set_len(32_000)
        .unwrap();

    let err = sink.finish().unwrap_err();
    assert!(matches!(err, MovieSinkError::Io(_)), "{err}");
    assert!(err.to_string().contains("changed size"), "{err}");
    assert_eq!(fs::read(&out).unwrap(), b"keep deliverable");
    assert_eq!(scratch.entries(), ["cut.mp4"]);
}
