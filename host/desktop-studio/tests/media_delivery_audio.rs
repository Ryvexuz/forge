#[path = "../src/media_delivery/audio_mixdown.rs"]
mod audio_mixdown_under_test;

use audio_mixdown_under_test::{
    ClipTiming, DEFAULT_BLOCK_FRAMES, DEFAULT_SAMPLE_RATE, MAX_GAIN_DB, MIN_GAIN_DB,
    MixStats, MixdownClipSpec, MixdownSpec, MixdownTrackSpec, VideoRate, aligned_sample_count,
    db_to_linear, f32_to_pcm16, frame_sample_range, linear_to_db, mix_to_buffer,
    stream_mix_blocks, stream_mix_frame_aligned, verify_av_sync, wav_data_len,
    wav_header_pcm16_stereo, write_mixdown_wav,
};
use desktop_studio::media_workspace::{MediaWorkspaceConfig, workspace_from_studio};
use desktop_studio::studio_shell::MediaStudioState;
use mediaio::{limits::DecodeLimits, wav::decode_wav};
use nle::{AudioMixer, Fade, FadeCurve, MixClip, MixTrack, NleTimeline, StereoF32, TrackKind};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

fn constant_stereo(len: usize, left: f32, right: f32) -> Arc<[StereoF32]> {
    Arc::from(vec![[left, right]; len])
}

fn sine_stereo(len: usize, sample_rate: u32, hz: f32, amp: f32) -> Arc<[StereoF32]> {
    Arc::from(
        (0..len)
            .map(|i| {
                let v = (std::f32::consts::TAU * hz * i as f32 / sample_rate as f32).sin() * amp;
                [v, v]
            })
            .collect::<Vec<_>>(),
    )
}

fn scratch_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "iw4e-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn exact_sample_alignment_for_24_30_60_and_fractional_rates() {
    let cases = [
        (VideoRate::FPS_24, 48_000, 24, 48_000),
        (VideoRate::FPS_24, 48_000, 1, 2_000),
        (VideoRate::FPS_30, 48_000, 30, 48_000),
        (VideoRate::FPS_30, 48_000, 15, 24_000),
        (VideoRate::FPS_60, 48_000, 60, 48_000),
        (VideoRate::FPS_60, 48_000, 1, 800),
        (VideoRate::FPS_25, 48_000, 25, 48_000),
        // Non-integer samples per frame: 44100 / 24 = 1837.5
        (VideoRate::FPS_24, 44_100, 1, 1_837),
        (VideoRate::FPS_24, 44_100, 2, 3_675),
        (VideoRate::FPS_24, 44_100, 24, 44_100),
        // Fractional broadcast rates: floor(frames * rate * den / num)
        (VideoRate::FPS_23_976, 48_000, 24, 48_048),
        (VideoRate::FPS_29_97, 48_000, 30, 48_048),
        (VideoRate::FPS_59_94, 48_000, 60, 48_048),
        (VideoRate::FPS_29_97, 48_000, 100, 160_160),
    ];

    for (fps, rate, frames, expected) in cases {
        let actual = aligned_sample_count(frames, rate, fps).unwrap();
        assert_eq!(actual, expected, "fps={fps:?} rate={rate} frames={frames}");

        // Verify per-frame ranges partition 0..expected with zero drift.
        let mut cursor = 0u64;
        for f in 0..frames {
            let r = frame_sample_range(f, rate, fps).unwrap();
            assert_eq!(r.start, cursor, "gap/overlap at frame {f} fps={fps:?}");
            cursor = r.end;
        }
        assert_eq!(cursor, expected, "total drift for fps={fps:?} rate={rate}");
    }

    assert!(VideoRate::FPS_24.as_f64() > 23.9);
    assert!(VideoRate::new(0, 1).is_err());
    assert!(VideoRate::new(24, 0).is_err());
    assert!(aligned_sample_count(10, 4_000, VideoRate::FPS_24).is_err());
    assert!(aligned_sample_count(10, 48_000, VideoRate { num: 0, den: 1 }).is_err());
    assert_eq!(DEFAULT_SAMPLE_RATE, 48_000);
    assert_eq!(DEFAULT_BLOCK_FRAMES, 8_192);
    assert_eq!((MIN_GAIN_DB, MAX_GAIN_DB), (-96.0, 24.0));
}

#[test]
fn multitrack_mix_applies_gain_fades_mute_and_solo() {
    let mut spec = MixdownSpec::new(48_000, VideoRate::FPS_24, 24);
    spec.block_frames = 5_000; // force multiple blocks with short tail
    spec.master_gain_db = 0.0;

    // Track 0: 0.4 L / 0.2 R at -6 dB (~0.5x linear)
    let half_db = linear_to_db(0.5).unwrap();
    let track0 = MixdownTrackSpec::new("BED")
        .with_linear_gain(0.5)
        .unwrap();
    assert!((track0.gain_db - half_db).abs() < 1e-5);
    assert!((db_to_linear(half_db) - 0.5).abs() < 1e-5);

    // Track 1: 0.2 L / 0.6 R with 1000-sample linear fade-in & 1000-sample equal-power fade-out
    let track1 = MixdownTrackSpec::new("VOX").with_gain_db(0.0);
    // Track 2: muted track that must contribute nothing
    let track2 = MixdownTrackSpec::new("MUTE").with_mute(true);

    spec.tracks = vec![track0, track1, track2];
    let n = 48_000;
    spec.clips = vec![
        MixdownClipSpec::from_video_frames("bed_clip", 0, 0, 24, constant_stereo(n, 0.4, 0.2))
            .with_clip_id(1)
            .with_source_in(0)
            .with_gain_db(0.0),
        MixdownClipSpec::from_video_frames("vox_clip", 1, 0, 24, constant_stereo(n, 0.2, 0.6))
            .with_clip_id(2)
            .with_linear_gain(1.0)
            .unwrap()
            .with_fades(
                Fade::new(1_000, FadeCurve::Linear),
                Fade::new(1_000, FadeCurve::EqualPower),
            ),
        MixdownClipSpec::from_video_frames("muted_clip", 2, 0, 24, constant_stereo(n, 0.9, 0.9)),
    ];

    let mixed = mix_to_buffer(&spec).unwrap();
    assert_eq!(mixed.sample_count(), 48_000);
    assert_eq!(mixed.channels, 2);
    assert!(mixed.sync.is_locked());
    assert!(mixed.stats.is_clean());
    assert_eq!(mixed.stats.blocks, 10); // ceil(48000 / 5000)

    let buf = mixed.as_stereo_f32();
    // At sample 0: vox fade-in is 0.0, only bed * 0.5 plays.
    assert!((buf[0][0] - 0.2).abs() < 1e-4);
    assert!((buf[0][1] - 0.1).abs() < 1e-4);

    // Mid-clip (sample 20000): bed * 0.5 + vox = [0.2 + 0.2, 0.1 + 0.6] = [0.4, 0.7]
    assert!((buf[20_000][0] - 0.4).abs() < 1e-4);
    assert!((buf[20_000][1] - 0.7).abs() < 1e-4);

    // Mid fade-out (offset 47500 = 500 into 1000-sample equal-power fade-out -> sin(pi/4))
    let ep = FadeCurve::EqualPower.gain(0.5);
    assert!((buf[47_500][0] - (0.2 + 0.2 * ep)).abs() < 1e-4);
    assert!((buf[47_500][1] - (0.1 + 0.6 * ep)).abs() < 1e-4);

    // Verify solo isolates only soloed & unmuted tracks.
    let mut solo_spec = spec.clone();
    solo_spec.tracks[1] = solo_spec.tracks[1].clone().with_solo(true);
    assert!(solo_spec.any_solo());
    assert!(solo_spec.track_effectively_muted(&solo_spec.tracks[0]));
    assert!(!solo_spec.track_effectively_muted(&solo_spec.tracks[1]));
    let solo_mixed = mix_to_buffer(&solo_spec).unwrap();
    assert!((solo_mixed.as_stereo_f32()[20_000][0] - 0.2).abs() < 1e-4);
    assert!((solo_mixed.as_stereo_f32()[20_000][1] - 0.6).abs() < 1e-4);

    // If a soloed track is also muted, mute wins (silence).
    solo_spec.tracks[1].mute = true;
    let both_mixed = mix_to_buffer(&solo_spec).unwrap();
    assert_eq!(both_mixed.stats.peak_amplitude, 0.0);
    assert!(both_mixed.stats.integrated_lufs.is_none());

    // Frame-aligned streaming must match buffer mix bit-for-bit.
    let mut streamed = Vec::new();
    let (stream_stats, stream_sync) =
        stream_mix_frame_aligned(&spec, |frame_idx, first_sample, samples| {
            let expected = frame_sample_range(frame_idx, spec.sample_rate, spec.fps)?;
            assert_eq!(first_sample, expected.start);
            assert_eq!(samples.len() as u64, expected.end - expected.start);
            streamed.extend_from_slice(samples);
            Ok(())
        })
        .unwrap();
    assert_eq!(streamed, mixed.as_stereo_f32());
    assert_eq!(stream_stats.sample_count, mixed.stats.sample_count);
    assert_eq!(stream_stats.integrated_lufs, mixed.stats.integrated_lufs);
    assert!(stream_sync.is_locked());

    // Frame slice helpers match too.
    let f5_f32 = mixed.frame_slice_f32(5).unwrap();
    let f5_i16 = mixed.frame_slice_i16(5).unwrap();
    assert_eq!(f5_f32.len(), 2_000);
    assert_eq!(f5_i16.len(), 2_000);
    assert_eq!(f5_i16[0], [f32_to_pcm16(f5_f32[0][0]), f32_to_pcm16(f5_f32[0][1])]);
    assert_eq!(mixed.interleaved_f32().len(), 48_000 * 2);
    assert_eq!(mixed.to_stereo_i16().len(), 48_000);
    assert_eq!(mixed.to_interleaved_i16().len(), 48_000 * 2);
    assert!(mixed.frame_slice_f32(24).is_err());
}

#[test]
fn clip_boundary_av_sync_has_zero_drift_and_detects_mismatch() {
    let fps = VideoRate::FPS_29_97;
    let rate = 48_000;
    let total_frames = 30;
    let total_samples = aligned_sample_count(total_frames, rate, fps).unwrap();

    // Three back-to-back clips covering frames [0..10), [10..21), [21..30).
    let mut spec = MixdownSpec::new(rate, fps, total_frames);
    spec.tracks = vec![MixdownTrackSpec::new("A1")];
    for (label, start, dur, amp) in [("c1", 0, 10, 0.2), ("c2", 10, 11, 0.5), ("c3", 21, 9, 0.8)] {
        let timing = ClipTiming::VideoFrames {
            start_frame: start,
            duration_frames: dur,
        };
        let range = timing.resolve_sample_range(rate, fps).unwrap();
        let len = (range.end - range.start) as usize;
        spec.clips.push(MixdownClipSpec::from_video_frames(
            label,
            0,
            start,
            dur,
            constant_stereo(len, amp, amp),
        ));
    }

    let mixed = mix_to_buffer(&spec).unwrap();
    assert_eq!(mixed.sample_count(), total_samples);
    assert!(mixed.sync.is_locked());
    assert_eq!(mixed.sync.max_abs_drift_samples, 0);
    assert_eq!(mixed.sync.verified_transitions, 2);
    assert_eq!(mixed.sync.boundary_checks.len(), 3);

    // Check exact sample values right across both clip transitions.
    let b1 = aligned_sample_count(10, rate, fps).unwrap() as usize;
    let b2 = aligned_sample_count(21, rate, fps).unwrap() as usize;
    let s = mixed.as_stereo_f32();
    assert!((s[b1 - 1][0] - 0.2).abs() < 1e-6);
    assert!((s[b1][0] - 0.5).abs() < 1e-6);
    assert!((s[b2 - 1][0] - 0.5).abs() < 1e-6);
    assert!((s[b2][0] - 0.8).abs() < 1e-6);

    // Now build a drifted mixer with clip 2 shifted by +1 sample and verify detection.
    let mut drifted = AudioMixer::new(rate).unwrap();
    drifted.add_track(MixTrack::default()).unwrap();
    for (i, clip) in spec.clips.iter().enumerate() {
        let r = clip.timing.resolve_sample_range(rate, fps).unwrap();
        drifted
            .add_clip(MixClip {
                track: 0,
                start: r.start + u64::from(i == 1),
                source_in: 0,
                frames: r.end - r.start,
                gain_db: 0.0,
                fade_in: Fade::NONE,
                fade_out: Fade::NONE,
                source: Arc::clone(&clip.source),
            })
            .unwrap();
    }
    let err = verify_av_sync(&spec, &drifted).unwrap_err();
    assert!(err.contains("drift"), "unexpected error: {err}");
}

#[test]
fn peak_overs_and_bs1770_loudness_stats_are_accurate() {
    // 1. Two-track overlap pushing peak to 1.4 -> every channel sample exceeds 1.0.
    let mut hot = MixdownSpec::new(48_000, VideoRate::FPS_24, 24);
    hot.tracks = vec![MixdownTrackSpec::new("A1"), MixdownTrackSpec::new("A2")];
    let n = 48_000;
    hot.clips = vec![
        MixdownClipSpec::from_video_frames("l", 0, 0, 24, constant_stereo(n, 0.7, 0.7)),
        MixdownClipSpec::from_video_frames("r", 1, 0, 24, constant_stereo(n, 0.7, 0.7)),
    ];
    let hot_buf = mix_to_buffer(&hot).unwrap();
    assert!((hot_buf.stats.peak_amplitude - 1.4).abs() < 1e-5);
    assert_eq!(hot_buf.stats.overs, (n * 2) as u64);
    assert_eq!(hot_buf.stats.non_finite, 0);
    assert!(!hot_buf.stats.is_clean());
    // Encoded PCM16 saturates cleanly to i16::MAX.
    assert_eq!(hot_buf.to_stereo_i16()[0], [i16::MAX, i16::MAX]);

    // 2. 1 kHz stereo sine at 0.5 amplitude (-6.02 dBFS) for 2 seconds at 48 kHz.
    // For stereo 1 kHz sine of amplitude A, each channel has mean-square A^2 / 2,
    // sum of both channels = A^2, so BS.1770 integrated loudness ≈ 20*log10(A) ≈ -6.02 LUFS
    // (within ~0.1 dB due to K-weighting at 1 kHz).
    let mut tone_spec = MixdownSpec::new(48_000, VideoRate::FPS_24, 48);
    tone_spec.tracks = vec![MixdownTrackSpec::new("TONE")];
    tone_spec.clips = vec![MixdownClipSpec::from_video_frames(
        "sine_1khz",
        0,
        0,
        48,
        sine_stereo(96_000, 48_000, 1_000.0, 0.5),
    )];
    let tone_buf = mix_to_buffer(&tone_spec).unwrap();
    assert!(tone_buf.stats.is_clean());
    let lufs = tone_buf.stats.integrated_lufs.expect("expected LUFS for 2s 1kHz sine");
    assert!((lufs - (-6.02)).abs() < 0.25, "unexpected LUFS: {lufs}");
    let report = tone_buf.stats.loudness.expect("loudness report");
    assert_eq!(report.integrated_lufs, Some(lufs));
    assert!(report.sample_peak_dbfs.is_some());
    assert!(report.true_peak_dbtp_approx.is_some());

    // 3. Disabling loudness metering leaves integrated_lufs / loudness as None.
    tone_spec.measure_loudness = false;
    let no_lufs = mix_to_buffer(&tone_spec).unwrap();
    assert!(no_lufs.stats.integrated_lufs.is_none());
    assert!(no_lufs.stats.loudness.is_none());

    // 4. MixStats::from_nle_stats conversion.
    let converted = MixStats::from_nle_stats(nle::MixStats {
        frames: 100,
        peak: 0.5,
        clipped: 0,
        non_finite: 0,
    });
    assert_eq!(converted.sample_count, 100);
    assert!(converted.is_clean());
}

#[test]
fn streamed_wav_header_payload_and_atomic_cancel_safety() {
    let dir = scratch_dir("wav");
    let wav_path = dir.join("delivery_mix.wav");

    let mut spec = MixdownSpec::new(48_000, VideoRate::FPS_24, 30);
    spec.block_frames = 4_096; // force tail block
    spec.tracks = vec![MixdownTrackSpec::new("A1")];
    let total = spec.expected_sample_count().unwrap() as usize;
    spec.clips = vec![MixdownClipSpec::from_video_frames(
        "tone",
        0,
        0,
        30,
        sine_stereo(total, 48_000, 440.0, 0.35),
    )];

    let mut progress_steps = 0usize;
    let report = write_mixdown_wav(&spec, &wav_path, |frac| {
        assert!((0.0..=1.0).contains(&frac));
        progress_steps += 1;
        Ok(())
    })
    .unwrap();

    assert!(progress_steps >= 2);
    assert_eq!(report.path, wav_path);
    assert_eq!(report.sample_rate, 48_000);
    assert_eq!(report.channels, 2);
    assert_eq!(report.data_bytes as u64, total as u64 * 4);
    assert_eq!(report.wav_bytes, 44 + report.data_bytes as u64);
    assert!(report.sync.is_locked());
    assert!(report.stats.is_clean());

    let bytes = fs::read(&wav_path).unwrap();
    assert_eq!(bytes.len() as u64, report.wav_bytes);
    assert_eq!(
        &bytes[..44],
        &wav_header_pcm16_stereo(48_000, report.data_bytes)
    );
    assert_eq!(wav_data_len(total as u64), Some(report.data_bytes));

    // Decodes cleanly via mediaio::wav::decode_wav with exact length and sample rate.
    let decoded = decode_wav(&bytes, &DecodeLimits::standard_4k()).unwrap();
    assert_eq!(decoded.sample_rate, 48_000);
    assert_eq!(decoded.channels, 2);
    assert_eq!(decoded.data.len(), total * 4);

    // Bit-for-bit parity with MixedAudioBuffer::encode_wav_bytes() and nle::AudioMixer::mix_pcm16().
    let buf = mix_to_buffer(&spec).unwrap();
    assert_eq!(bytes, buf.encode_wav_bytes().unwrap());
    let mixer = spec.build_mixer().unwrap();
    let (nle_pcm, _) = mixer.mix_pcm16(0, total);
    let nle_bytes: Vec<u8> = nle_pcm
        .iter()
        .flatten()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    assert_eq!(&bytes[44..], &nle_bytes[..]);

    // Cancelling mid-write removes temp file and leaves the previous deliverable intact.
    let sentinel_before = bytes.clone();
    let err = write_mixdown_wav(&spec, &wav_path, |frac| {
        if frac > 0.3 {
            return Err("cancelled".into());
        }
        Ok(())
    })
    .unwrap_err();
    assert_eq!(err, "cancelled");
    assert_eq!(fs::read(&wav_path).unwrap(), sentinel_before);
    let entries: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["delivery_mix.wav"]);

    // Reject symlinks cleanly on Unix.
    #[cfg(unix)]
    {
        let link = dir.join("symlink_mix.wav");
        std::os::unix::fs::symlink(&wav_path, &link).unwrap();
        let sym_err = write_mixdown_wav(&spec, &link, |_| Ok(())).unwrap_err();
        assert!(sym_err.contains("symlink"), "unexpected error: {sym_err}");
    }

    // Refuse > 4 GiB RIFF WAV limit.
    let over_max = (u64::from(u32::MAX) - 36) / 4 + 1;
    assert_eq!(wav_data_len(over_max), None);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn empty_and_silent_timelines_produce_clean_output() {
    let dir = scratch_dir("empty-silent");

    // 1. Empty timeline: 0 video frames -> 0 samples, valid 44-byte WAV.
    let empty = MixdownSpec::new(48_000, VideoRate::FPS_24, 0);
    let empty_buf = mix_to_buffer(&empty).unwrap();
    assert_eq!(empty_buf.sample_count(), 0);
    assert_eq!(empty_buf.stats.peak_amplitude, 0.0);
    assert_eq!(empty_buf.stats.overs, 0);
    assert!(empty_buf.stats.integrated_lufs.is_none());
    assert!(empty_buf.sync.is_locked());

    let empty_wav = dir.join("empty.wav");
    let empty_rep = write_mixdown_wav(&empty, &empty_wav, |_| Ok(())).unwrap();
    assert_eq!(empty_rep.data_bytes, 0);
    assert_eq!(empty_rep.wav_bytes, 44);
    let empty_bytes = fs::read(&empty_wav).unwrap();
    assert_eq!(&empty_bytes[40..44], &0u32.to_le_bytes());

    // 2. Silent timeline: 24 frames at 24 fps, no clips -> 48000 zero samples.
    let silent = MixdownSpec::new(48_000, VideoRate::FPS_24, 24);
    let silent_buf = mix_to_buffer(&silent).unwrap();
    assert_eq!(silent_buf.sample_count(), 48_000);
    assert!(silent_buf.as_stereo_f32().iter().all(|&f| f == [0.0, 0.0]));
    assert_eq!(silent_buf.stats.peak_amplitude, 0.0);
    assert!(silent_buf.stats.integrated_lufs.is_none());
    assert!(silent_buf.sync.is_locked());

    // Streaming block callback on silent timeline emits exact total samples.
    let mut seen = 0u64;
    let (s_stats, s_sync) = stream_mix_blocks(&silent, |block| {
        assert_eq!(block.start_sample, seen);
        seen += block.samples.len() as u64;
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, 48_000);
    assert_eq!(s_stats.sample_count, 48_000);
    assert!(s_sync.is_locked());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn builds_spec_from_media_workspace_and_nle_timeline() {
    // 1. From live MediaWorkspace
    let cfg = MediaWorkspaceConfig {
        width: 64,
        height: 36,
        fps: 24,
        sample_rate: 48_000,
        cache_bytes: 1 << 20,
    };
    let ws = workspace_from_studio(&MediaStudioState::default(), cfg).unwrap();
    let spec = MixdownSpec::from_media_workspace(&ws).unwrap();
    assert_eq!(spec.sample_rate, 48_000);
    assert_eq!(spec.fps, VideoRate::FPS_24);
    assert_eq!(spec.total_frames, ws.frame_count());
    let buf = mix_to_buffer(&spec).unwrap();
    assert_eq!(buf.sample_count(), ws.frame_count() * 2_000);
    assert!(buf.sync.is_locked());
    assert!(buf.stats.peak_amplitude > 0.0);

    // 2. From NleTimeline with track override (mute/solo) and per-clip fade/gain
    let mut edit = NleTimeline::new(48_000, 24, 8, 16);
    let a1 = edit.add_track_kind("A1", TrackKind::Audio).unwrap();
    let a2 = edit.add_track_kind("A2", TrackKind::Audio).unwrap();
    let c1 = edit.add_clip(a1, 10, 0, 24_000, 0, 24_000).unwrap();
    let c2 = edit.add_clip(a2, 11, 24_000, 24_000, 0, 24_000).unwrap();
    let mut sources = BTreeMap::new();
    sources.insert(10, constant_stereo(24_000, 0.25, 0.25));
    sources.insert(11, constant_stereo(24_000, 0.75, 0.75));
    let mut fades = BTreeMap::new();
    fades.insert(c1, (Fade::new(100, FadeCurve::Linear), Fade::NONE));
    let mut gains = BTreeMap::new();
    gains.insert(c2, 0.0);
    let mut overrides = BTreeMap::new();
    overrides.insert(a1, MixdownTrackSpec::new("DIALOGUE"));
    overrides.insert(a2, MixdownTrackSpec::new("MUSIC").with_mute(true));

    let tl_spec = MixdownSpec::from_timeline(
        &edit,
        48_000,
        VideoRate::FPS_24,
        24,
        &sources,
        &fades,
        &gains,
        &overrides,
    )
    .unwrap();
    let tl_buf = mix_to_buffer(&tl_spec).unwrap();
    assert!(tl_buf.sync.is_locked());
    assert!((tl_buf.as_stereo_f32()[10_000][0] - 0.25).abs() < 1e-5);
    assert_eq!(tl_buf.as_stereo_f32()[30_000][0], 0.0); // muted A2
}

#[test]
fn invalid_specs_fail_closed() {
    let mut spec = MixdownSpec::new(48_000, VideoRate::FPS_24, 24);
    spec.tracks = vec![MixdownTrackSpec::new("A1")];

    // Zero block_frames
    let mut bad = spec.clone();
    bad.block_frames = 0;
    assert!(bad.validate().is_err());

    // Out-of-range gain
    let mut bad = spec.clone();
    bad.master_gain_db = 30.0;
    assert!(bad.validate().is_err());
    assert!(linear_to_db(0.0).is_err());
    assert!(linear_to_db(-1.0).is_err());
    assert!(linear_to_db(f32::NAN).is_err());

    // Missing track index
    let mut bad = spec.clone();
    bad.clips = vec![MixdownClipSpec::from_samples(
        "orphan",
        5,
        0,
        100,
        constant_stereo(100, 0.1, 0.1),
    )];
    assert!(bad.validate().is_err());

    // Non-finite source sample rejected
    let mut bad = spec.clone();
    bad.clips = vec![MixdownClipSpec::from_samples(
        "nan",
        0,
        0,
        4,
        Arc::from([[0.0, f32::NAN]; 4]),
    )];
    assert!(bad.validate().is_err());

    // Zero-length sample clip rejected
    let mut bad = spec;
    bad.clips = vec![MixdownClipSpec::from_samples(
        "empty",
        0,
        0,
        0,
        Arc::from([[0.0, 0.0]; 1]),
    )];
    assert!(bad.validate().is_err());
}
