//! Exercise complete delivery sets with real staged encoding and decoding.
use crate::scratch;
use foundation::path::Canonical as _;

use desktop_studio::media_delivery::{
    audio_mixdown::{MixdownClipSpec, MixdownSpec, MixdownTrackSpec, VideoRate},
    deliver::{
        DELIVERY_STAGING_SUFFIX, DeliveryConfig, DeliveryError, DeliveryJob, DeliveryManifest,
        DeliveryPhase, DeliveryReport,
    },
    movie_sink::MovieAudioCodec,
};
use foundation::sha256::sha256_hex;
use mediaio::{limits::DecodeLimits, wav::decode_wav};
use nle::{FrameSource, NleTimeline, TrackKind};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const FRAMES: u64 = 2;
const RATE: u32 = 48_000;
const PER_FRAME: usize = 2_000;
const STEP: u64 = 50_000;

struct Levels;

impl FrameSource for Levels {
    fn frame_count(&self, asset: u32) -> Option<u64> {
        (asset == 1).then_some(FRAMES)
    }

    fn decode(&mut self, asset: u32, frame: u64, w: u32, h: u32) -> Result<Vec<u8>, String> {
        assert_eq!(asset, 1);
        assert!(frame < FRAMES);
        let level = if frame == 0 { 32 } else { 208 };
        Ok([level, level, level, 255].repeat(w as usize * h as usize))
    }
}

struct Files {
    root: PathBuf,
    movie: PathBuf,
    wav: PathBuf,
    manifest: PathBuf,
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Files {
    fn new() -> Self {
        let root = scratch::create_dir(std::env::temp_dir(), "studio-movie-set")
            .canonical()
            .unwrap();
        // Public delivery permits different sibling directories for all roles.
        for sub in ["picture", "sound", "index"] {
            fs::create_dir(root.join(sub)).unwrap();
        }
        Self {
            movie: root.join("picture/cut.mov"),
            wav: root.join("sound/cut.wav"),
            manifest: root.join("index/cut.json"),
            root,
        }
    }

    fn config(&self) -> DeliveryConfig {
        DeliveryConfig::uhd_4k(&self.movie, 24)
            .with_audio_codec(MovieAudioCodec::Pcm16)
            .with_manifest_path(&self.manifest)
            .with_sidecar_wav_path(&self.wav)
            .with_cache_frames(1)
            .with_progress_chunk(1)
    }

    fn previous(&self) {
        fs::write(&self.movie, b"old film").unwrap();
        fs::write(&self.wav, b"old wave").unwrap();
        fs::write(&self.manifest, b"old manifest").unwrap();
    }

    fn assert_prior_bytes(&self, wav: &[u8]) {
        assert_eq!(fs::read(&self.movie).unwrap(), b"old film");
        assert_eq!(fs::read(&self.wav).unwrap(), wav);
        assert_eq!(fs::read(&self.manifest).unwrap(), b"old manifest");
    }

    fn assert_previous(&self, wav: &[u8]) {
        self.assert_prior_bytes(wav);
        self.assert_only_members();
    }

    fn assert_only_members(&self) {
        for path in [&self.movie, &self.wav, &self.manifest] {
            let entries = fs::read_dir(path.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>();
            assert_eq!(entries.as_slice(), std::slice::from_ref(path));
            assert!(fs::metadata(path).unwrap().len() > 0);
        }
    }

    fn staged_wav(&self) -> PathBuf {
        let paths = fs::read_dir(self.wav.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.to_string_lossy().ends_with(DELIVERY_STAGING_SUFFIX))
            .collect::<Vec<_>>();
        assert_eq!(paths.len(), 1);
        paths[0].clone()
    }
}

fn deliver(
    config: DeliveryConfig,
    on_verify: impl FnOnce(&DeliveryJob),
) -> Result<DeliveryReport, DeliveryError> {
    let mut timeline = NleTimeline::new(1_200_000, 24, 4, 8);
    let picture = timeline.add_track("V1").unwrap();
    let audio = timeline.add_track_kind("A1", TrackKind::Audio).unwrap();
    for (track, asset) in [(picture, 1), (audio, 2)] {
        timeline
            .add_clip(track, asset, 0, FRAMES * STEP, 0, FRAMES * STEP)
            .unwrap();
    }
    let mut mix = MixdownSpec::new(RATE, VideoRate::FPS_24, FRAMES);
    mix.tracks.push(MixdownTrackSpec::new("channel check"));
    // Fixed DC levels on either side of the frame boundary exercise channel
    // order, integer conversion and exact sample count.
    let mut samples = vec![[0.125f32, -0.25]; PER_FRAME];
    samples.extend(vec![[-0.375, 0.0625]; PER_FRAME]);
    mix.clips.push(MixdownClipSpec::from_video_frames(
        "levels",
        0,
        0,
        FRAMES,
        samples.into(),
    ));
    let job = DeliveryJob::new(config).unwrap();
    let mut change = Some(on_verify);
    let mut complete = 0;
    let report = job.deliver(&timeline, Levels, &mix, &mut |p| {
        if p.phase == DeliveryPhase::VerifyManifest && p.phase_fraction == 0.0 {
            change.take().unwrap()(&job);
        }
        if p.overall_percent == 100.0 {
            complete += 1;
        }
    });
    assert!(
        change.is_none(),
        "delivery did not reach verification: {report:?}"
    );
    assert_eq!(
        complete,
        usize::from(report.is_ok()),
        "stale completion status"
    );
    report
}

fn decode(path: &Path, args: &[&str]) -> Vec<u8> {
    let ffmpeg = desktop_studio::resolve_studio_ffmpeg().unwrap();
    let result = Command::new(ffmpeg)
        .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
        .arg(path)
        .args(["-threads", "1"])
        .args(args)
        .arg("pipe:1")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn check_picture(path: &Path) {
    let rgb = decode(
        path,
        &[
            "-an",
            "-vf",
            "scale=2:2",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
        ],
    );
    assert_eq!(rgb.len(), 2 * 2 * 3 * FRAMES as usize);
    assert!(rgb[..12].iter().all(|&v| v < 90), "dark first frame");
    assert!(rgb[12..].iter().all(|&v| v > 150), "bright last frame");
}

fn check_set(files: &Files, report: &DeliveryReport) {
    files.assert_only_members();
    let manifest =
        DeliveryManifest::from_json_str(&fs::read_to_string(&files.manifest).unwrap()).unwrap();
    assert_eq!(manifest.output_path, files.movie.to_string_lossy());
    assert_eq!(manifest.sidecar_wav_path.as_deref(), files.wav.to_str());
    let movie = fs::read(&files.movie).unwrap();
    let wav = fs::read(&files.wav).unwrap();
    assert_eq!(manifest.file_bytes, movie.len() as u64);
    assert_eq!(manifest.sha256_hex, sha256_hex(&movie));
    assert_eq!(manifest.sha256_hex, report.manifest.sha256_hex);
    assert_eq!(manifest.sidecar_wav_sha256_hex, Some(sha256_hex(&wav)));
    assert_eq!(manifest.frame_count, FRAMES);
    assert_eq!(manifest.audio_sample_count, (PER_FRAME * 2) as u64);
    let sidecar = decode_wav(&wav, &DecodeLimits::standard_4k()).unwrap();
    assert_eq!((sidecar.channels, sidecar.sample_rate), (2, RATE));
    let movie_pcm = decode(&files.movie, &["-vn", "-c:a", "pcm_s16le", "-f", "s16le"]);
    assert_eq!(movie_pcm.len(), PER_FRAME * 2 * 4);
    assert_eq!(movie_pcm, sidecar.data);
    for (index, sample) in movie_pcm.as_chunks::<4>().0.iter().enumerate() {
        let left = i16::from_le_bytes(sample[..2].try_into().unwrap());
        let right = i16::from_le_bytes(sample[2..].try_into().unwrap());
        let expected = if index < PER_FRAME {
            (4096, -8192)
        } else {
            (-12288, 2048)
        };
        assert_eq!((left, right), expected, "sample {index}");
    }
    check_picture(&files.movie);
}

#[test]
fn missing_wav_at_verification_preserves_the_previous_set_and_retry_decodes() {
    let files = Files::new();
    files.previous();
    let error = deliver(files.config(), |_| {
        fs::remove_file(files.staged_wav()).unwrap()
    })
    .unwrap_err();
    assert!(
        matches!(error, DeliveryError::Io(_) | DeliveryError::Verification(_)),
        "{error}"
    );
    files.assert_previous(b"old wave");
    let report = deliver(files.config(), |_| files.assert_prior_bytes(b"old wave")).unwrap();
    check_set(&files, &report);
}

#[test]
fn same_size_sidecar_edit_does_not_get_overwritten() {
    let files = Files::new();
    files.previous();
    let error = deliver(files.config(), |_| {
        fs::write(&files.wav, b"new wave").unwrap()
    })
    .unwrap_err();
    assert!(error.to_string().contains("cut.wav"), "{error}");
    files.assert_previous(b"new wave");
}

#[test]
fn staged_sidecar_bytes_must_still_match_its_digest() {
    let files = Files::new();
    files.previous();
    let error = deliver(files.config(), |_| {
        let path = files.staged_wav();
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(path, bytes).unwrap();
    })
    .unwrap_err();
    assert!(matches!(error, DeliveryError::Verification(_)), "{error}");
    files.assert_previous(b"old wave");
}

#[test]
fn cancellation_during_verification_keeps_the_previous_set() {
    let files = Files::new();
    files.previous();
    let error = deliver(files.config(), DeliveryJob::cancel).unwrap_err();
    assert_eq!(
        error,
        DeliveryError::Cancelled {
            phase: DeliveryPhase::VerifyManifest,
            frames_rendered: FRAMES
        }
    );
    files.assert_previous(b"old wave");
}

#[test]
fn movie_only_delivers_no_unrequested_manifest_or_audio_file() {
    let files = Files::new();
    let movie = files.movie.with_extension("mp4");
    let report = deliver(
        DeliveryConfig::uhd_4k(&movie, 24).with_cache_frames(1),
        |_| {},
    )
    .unwrap();
    assert!(report.manifest_path.is_none() && report.sidecar_wav_path.is_none());
    assert_eq!(report.output_path, movie);
    assert_eq!(
        report.manifest.sha256_hex,
        sha256_hex(&fs::read(&movie).unwrap())
    );
    assert_eq!(fs::read_dir(movie.parent().unwrap()).unwrap().count(), 1);
    for other in [
        files.manifest.parent().unwrap(),
        files.wav.parent().unwrap(),
    ] {
        assert_eq!(fs::read_dir(other).unwrap().count(), 0);
    }
    check_picture(&movie);
    assert!(!decode(&movie, &["-vn", "-c:a", "pcm_s16le", "-f", "s16le"]).is_empty());
}

#[cfg(unix)]
#[test]
fn a_sidecar_hard_link_to_the_movie_is_a_conflicting_destination() {
    let files = Files::new();
    fs::write(&files.movie, b"previous").unwrap();
    fs::hard_link(&files.movie, &files.wav).unwrap();
    assert!(matches!(
        files.config().validate(),
        Err(DeliveryError::Config(_))
    ));
    assert_eq!(fs::read(&files.movie).unwrap(), b"previous");
    assert_eq!(fs::read(&files.wav).unwrap(), b"previous");
    assert!(!files.manifest.exists());
}
