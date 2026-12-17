use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::codec::{
    AudioCodec, AudioStreamConfig, BackendStatus, CodecBackendId, CodecDirection, CodecError,
    CodecId, CodecPolicy, CodecRegistry, EncodedPacket, Rational, VideoCodec, VideoStreamConfig,
};
use mediaio::container::{
    BitstreamFilter, ContainerError, Demuxer, DemuxerOptions, Muxer, TrackKind, probe_file,
};
use mediaio::ffmpeg_cli::{
    EXPECTED_LIBRARY_NAME, EXPECTED_MAJOR_MINOR, FfmpegCliError, ffmpeg_version_info,
    resolve_ffmpeg, resolve_ffmpeg_in_root, resolve_ffprobe, validate_ffmpeg_version_output,
};
use mediaio::ffmpeg_native::{
    AudioEncodeConfig, EncodeConfig, FfmpegNative, demux_decode_audio_from_file,
    encode_mux_audio_to_file, encode_mux_av_to_file,
};
use mediaio::image::mse_and_psnr_u8;
use mediaio::limits::DecodeLimits;
use mediaio::pattern::{generate_yuv420_frame, read_index};
use mediaio::video::VideoFrame;
use mediaio::yuv::{YuvSpec, yuv420_to_rgba8};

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
            "broadsword_mediaio_codec_{tag}_{}_{seq}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn generate_sine_i16_stereo(sample_rate: u32, frames: usize, hz_l: f64, hz_r: f64) -> AudioBuffer {
    let mut data = Vec::with_capacity(frames * 2 * 2);
    for i in 0..frames {
        let t = i as f64 / f64::from(sample_rate);
        let l = (14_000.0 * (std::f64::consts::TAU * hz_l * t).sin()).round() as i16;
        let r = (14_000.0 * (std::f64::consts::TAU * hz_r * t).sin()).round() as i16;
        data.extend_from_slice(&l.to_le_bytes());
        data.extend_from_slice(&r.to_le_bytes());
    }
    AudioBuffer {
        sample_rate,
        channels: 2,
        format: AudioSampleFormat::I16,
        data,
    }
}

fn generate_sine_f32_stereo(sample_rate: u32, frames: usize, hz_l: f64, hz_r: f64) -> AudioBuffer {
    let mut data = Vec::with_capacity(frames * 2 * 4);
    for i in 0..frames {
        let t = i as f64 / f64::from(sample_rate);
        let l = 0.45_f32 * (std::f64::consts::TAU * hz_l * t).sin() as f32;
        let r = 0.45_f32 * (std::f64::consts::TAU * hz_r * t).sin() as f32;
        data.extend_from_slice(&l.to_le_bytes());
        data.extend_from_slice(&r.to_le_bytes());
    }
    AudioBuffer {
        sample_rate,
        channels: 2,
        format: AudioSampleFormat::F32,
        data,
    }
}

#[test]
fn codec_registry_capabilities_policy_and_legacy_registration() {
    let ff = FfmpegNative::global().expect("staged LGPL FFmpeg must load");
    let default_reg = CodecRegistry::probe_with(CodecPolicy::default());
    let force_sw_reg = CodecRegistry::probe_with(CodecPolicy {
        force_software_ffmpeg: true,
        allow_cisco_openh264: false,
    });

    // Always-available royalty-free codecs in today's staged SDK.
    for (codec, dir) in [
        (CodecId::Video(VideoCodec::Ffv1), CodecDirection::Decode),
        (CodecId::Video(VideoCodec::Ffv1), CodecDirection::Encode),
        (CodecId::Video(VideoCodec::Mjpeg), CodecDirection::Decode),
        (CodecId::Video(VideoCodec::Mjpeg), CodecDirection::Encode),
        (CodecId::Video(VideoCodec::Vp8), CodecDirection::Decode),
        (CodecId::Audio(AudioCodec::Flac), CodecDirection::Decode),
        (CodecId::Audio(AudioCodec::Flac), CodecDirection::Encode),
        (CodecId::Audio(AudioCodec::PcmS16Le), CodecDirection::Decode),
        (CodecId::Audio(AudioCodec::PcmS16Le), CodecDirection::Encode),
        (CodecId::Audio(AudioCodec::PcmF32Le), CodecDirection::Decode),
        (CodecId::Audio(AudioCodec::PcmF32Le), CodecDirection::Encode),
        (CodecId::Audio(AudioCodec::Opus), CodecDirection::Decode),
        (CodecId::Audio(AudioCodec::Vorbis), CodecDirection::Decode),
    ] {
        assert_eq!(
            default_reg.selected_backend(codec, dir),
            Some(CodecBackendId::FfmpegRoyaltyFree),
            "expected FfmpegRoyaltyFree for {codec} {dir}"
        );
        let cap = default_reg.capability(codec, dir).unwrap();
        let rf_attempt = cap
            .attempts
            .iter()
            .find(|a| a.backend == CodecBackendId::FfmpegRoyaltyFree)
            .expect("FfmpegRoyaltyFree attempt must be recorded");
        assert_eq!(rf_attempt.status, BackendStatus::Available { hw: false });
    }

    // AV1 software decode MUST require `libdav1d` explicitly (never fooled by hwaccel-only built-in `av1`).
    let has_dav1d = ff.has_decoder("libdav1d").unwrap();
    let av1_sw_cap = force_sw_reg
        .capability(CodecId::Video(VideoCodec::Av1), CodecDirection::Decode)
        .unwrap();
    assert_eq!(
        av1_sw_cap.attempts.len(),
        1,
        "force_software_ffmpeg must route AV1 directly to FfmpegRoyaltyFree only"
    );
    assert_eq!(
        av1_sw_cap.attempts[0].backend,
        CodecBackendId::FfmpegRoyaltyFree
    );
    if has_dav1d {
        assert_eq!(av1_sw_cap.selected, Some(CodecBackendId::FfmpegRoyaltyFree));
    } else {
        assert_eq!(av1_sw_cap.selected, None);
        assert_eq!(av1_sw_cap.attempts[0].status, BackendStatus::MissingLibrary);
    }

    // `force_software_ffmpeg` routes VP9 directly to `FfmpegRoyaltyFree`, skipping HW backends.
    let vp9_default = default_reg
        .capability(CodecId::Video(VideoCodec::Vp9), CodecDirection::Decode)
        .unwrap();
    let vp9_sw = force_sw_reg
        .capability(CodecId::Video(VideoCodec::Vp9), CodecDirection::Decode)
        .unwrap();
    assert!(
        vp9_default.attempts.len() > 1,
        "default VP9 selection must probe HW backends before FfmpegRoyaltyFree"
    );
    assert_eq!(
        vp9_default.attempts.last().unwrap().backend,
        CodecBackendId::FfmpegRoyaltyFree
    );
    // Default VP9 decode is hardware-first (CODEC-design.md §2.4): NVDEC (WP-3) is selected when
    // its live `cuvidGetDecoderCaps` probe reports VP9 support; otherwise FfmpegRoyaltyFree. The
    // software VP9 decoder must stay available as the royalty-free fallback either way.
    let vp9_rf_attempt = vp9_default
        .attempts
        .iter()
        .find(|a| a.backend == CodecBackendId::FfmpegRoyaltyFree)
        .expect("FfmpegRoyaltyFree VP9 attempt must be recorded");
    assert_eq!(
        vp9_rf_attempt.status,
        BackendStatus::Available { hw: false }
    );
    let vp9_hw_available = vp9_default
        .attempts
        .iter()
        .find(|a| matches!(a.status, BackendStatus::Available { hw: true }))
        .map(|a| a.backend);
    match vp9_hw_available {
        Some(hw) => {
            assert_eq!(
                hw,
                CodecBackendId::Nvdec,
                "only NVDEC provides Linux VP9 HW decode today"
            );
            assert_eq!(vp9_default.selected, Some(CodecBackendId::Nvdec));
        }
        None => assert_eq!(
            vp9_default.selected,
            Some(CodecBackendId::FfmpegRoyaltyFree)
        ),
    }
    assert_eq!(vp9_sw.attempts.len(), 1);
    assert_eq!(
        vp9_sw.attempts[0].backend,
        CodecBackendId::FfmpegRoyaltyFree
    );
    assert_eq!(vp9_sw.selected, Some(CodecBackendId::FfmpegRoyaltyFree));

    // Temporary last-resort `FfmpegBundledLegacy` is decode-only, last in priority order,
    // and never selected by `FfmpegRoyaltyFree`.
    for codec in [
        CodecId::Video(VideoCodec::H264),
        CodecId::Video(VideoCodec::Hevc),
        CodecId::Audio(AudioCodec::Aac),
    ] {
        let dec_cap = default_reg
            .capability(codec, CodecDirection::Decode)
            .unwrap();
        assert_eq!(
            dec_cap.attempts.last().unwrap().backend,
            CodecBackendId::FfmpegBundledLegacy,
            "FfmpegBundledLegacy must always be last resort for {codec} decode"
        );
        assert!(
            dec_cap
                .attempts
                .iter()
                .all(|a| a.backend != CodecBackendId::FfmpegRoyaltyFree),
            "FfmpegRoyaltyFree must never be attempted for {codec}"
        );
        // `force_software_ffmpeg` must NOT route patent codecs to FfmpegRoyaltyFree.
        let sw_dec_cap = force_sw_reg
            .capability(codec, CodecDirection::Decode)
            .unwrap();
        assert!(
            sw_dec_cap
                .attempts
                .iter()
                .all(|a| a.backend != CodecBackendId::FfmpegRoyaltyFree),
            "force_software_ffmpeg must not route {codec} to FfmpegRoyaltyFree"
        );

        // Encoding H.264 / HEVC / AAC is unavailable in the codec layer (never bundled FFmpeg).
        let enc_cap = default_reg
            .capability(codec, CodecDirection::Encode)
            .unwrap();
        assert_eq!(
            enc_cap.selected, None,
            "{codec} encode must be unavailable in bundled codec layer"
        );
    }

    // Attempting to open an H.264 encoder returns structured `CodecError::Unavailable` with guidance.
    let err = default_reg
        .open_video_encoder(&VideoStreamConfig::encode(VideoCodec::H264, 320, 180, 30))
        .err()
        .expect("H.264 encode must be unavailable");
    assert!(
        matches!(err, CodecError::Unavailable { ref guidance, .. } if !guidance.is_empty()),
        "expected Unavailable with guidance, got {err:?}"
    );
}

#[test]
fn ffv1_video_roundtrip_default_and_force_software_reusing_frame_buffer() {
    let tmp = TempDir::new("ffv1_codec");
    let frames_in: Vec<VideoFrame> = (0..8_u32)
        .map(|i| {
            let mut f = generate_yuv420_frame(320, 180, i);
            f.pts = i as i64;
            f
        })
        .collect();

    for (tag, policy) in [
        ("default", CodecPolicy::default()),
        (
            "force_sw",
            CodecPolicy {
                force_software_ffmpeg: true,
                allow_cisco_openh264: false,
            },
        ),
    ] {
        let mkv_path = tmp.path.join(format!("ffv1_{tag}.mkv"));
        let reg = CodecRegistry::probe_with(policy);
        let enc_cfg = VideoStreamConfig::encode(VideoCodec::Ffv1, 320, 180, 30);
        let mut enc = reg
            .open_video_encoder(&enc_cfg)
            .expect("FFV1 encoder must open");
        assert_eq!(enc.backend(), CodecBackendId::FfmpegRoyaltyFree);

        let mut mux = Muxer::create(&mkv_path, Some("matroska")).expect("create mkv muxer");
        let v_stream = mux
            .add_video_stream(&enc_cfg, enc.extradata())
            .expect("add video stream");
        mux.start().expect("start muxer");

        let mut pkt_buf = Vec::new();
        for f in &frames_in {
            enc.push_frame(f).expect("push FFV1 frame");
            while let Some(meta) = enc.pull_packet(&mut pkt_buf).expect("pull FFV1 packet") {
                let pkt = EncodedPacket {
                    data: &pkt_buf,
                    pts: meta.pts,
                    dts: meta.dts,
                    duration: meta.duration,
                    is_keyframe: meta.is_keyframe,
                };
                mux.write_packet(v_stream, &pkt, enc_cfg.time_base)
                    .expect("write FFV1 packet");
            }
        }
        enc.finish().expect("finish FFV1 encoder");
        while let Some(meta) = enc.pull_packet(&mut pkt_buf).expect("drain FFV1 packet") {
            let pkt = EncodedPacket {
                data: &pkt_buf,
                pts: meta.pts,
                dts: meta.dts,
                duration: meta.duration,
                is_keyframe: meta.is_keyframe,
            };
            mux.write_packet(v_stream, &pkt, enc_cfg.time_base)
                .expect("write trailing FFV1 packet");
        }
        mux.finish().expect("finish muxer");

        let probed = probe_file(&mkv_path, &DecodeLimits::standard_4k()).expect("probe mkv");
        let vtrack = probed.first_video().expect("video track present");
        assert_eq!(vtrack.codec, CodecId::Video(VideoCodec::Ffv1));
        assert_eq!((vtrack.width, vtrack.height), (Some(320), Some(180)));

        let mut demux = Demuxer::open(&mkv_path, &DecodeLimits::standard_4k()).expect("open demux");
        let dec_cfg = demux
            .video_stream_config(vtrack.stream_index, DecodeLimits::standard_4k())
            .expect("video stream config");
        let mut dec = reg
            .open_video_decoder(&dec_cfg)
            .expect("FFV1 decoder must open");
        assert_eq!(dec.backend(), CodecBackendId::FfmpegRoyaltyFree);

        // Preallocate one reusable `VideoFrame` and verify zero heap reallocation across frames.
        let mut reusable = VideoFrame {
            width: 320,
            height: 180,
            y: vec![0_u8; 320 * 180],
            u: vec![0_u8; 160 * 90],
            v: vec![0_u8; 160 * 90],
            pts: 0,
        };
        let initial_y_ptr = reusable.y.as_ptr();
        let mut count = 0_usize;
        let mut prev_pts = i64::MIN;

        while let Some(pkt) = demux.next_packet().expect("demux packet") {
            if pkt.stream_index != vtrack.stream_index {
                continue;
            }
            dec.push_packet(&pkt.as_encoded()).expect("push packet");
            while dec.pull_frame_into(&mut reusable).expect("pull frame") {
                assert_eq!(
                    reusable.y.as_ptr(),
                    initial_y_ptr,
                    "pull_frame_into must reuse preallocated frame buffer without realloc"
                );
                assert!(reusable.pts > prev_pts, "PTS must strictly increase");
                prev_pts = reusable.pts;
                let expected = &frames_in[count];
                assert_eq!(reusable.y, expected.y, "FFV1 Y plane lossless mismatch");
                assert_eq!(reusable.u, expected.u, "FFV1 U plane lossless mismatch");
                assert_eq!(reusable.v, expected.v, "FFV1 V plane lossless mismatch");
                let rgba = yuv420_to_rgba8(&reusable, YuvSpec::BT709_LIMITED).unwrap();
                assert_eq!(read_index(&rgba, 320, 180).unwrap(), count as u32);
                count += 1;
            }
        }
        dec.flush().expect("flush decoder");
        while dec.pull_frame_into(&mut reusable).expect("drain frame") {
            let expected = &frames_in[count];
            assert_eq!(reusable.y, expected.y);
            assert_eq!(reusable.u, expected.u);
            assert_eq!(reusable.v, expected.v);
            count += 1;
        }
        assert_eq!(count, frames_in.len());
    }
}

#[test]
fn mjpeg_video_roundtrip_via_codec_registry() {
    let tmp = TempDir::new("mjpeg_codec");
    let mkv_path = tmp.path.join("clip_mjpeg.mkv");
    let frames_in: Vec<VideoFrame> = (0..4_u32)
        .map(|i| {
            let mut f = generate_yuv420_frame(320, 180, i);
            f.pts = i as i64;
            f
        })
        .collect();

    let reg = CodecRegistry::global();
    let enc_cfg = VideoStreamConfig::encode(VideoCodec::Mjpeg, 320, 180, 30);
    let mut enc = reg
        .open_video_encoder(&enc_cfg)
        .expect("MJPEG encoder must open");
    assert_eq!(enc.backend(), CodecBackendId::FfmpegRoyaltyFree);

    let mut mux = Muxer::create(&mkv_path, Some("matroska")).expect("create muxer");
    let sidx = mux
        .add_video_stream(&enc_cfg, enc.extradata())
        .expect("add mjpeg stream");
    mux.start().expect("start muxer");

    let mut pkt_buf = Vec::new();
    for f in &frames_in {
        enc.push_frame(f).expect("push MJPEG frame");
        while let Some(meta) = enc.pull_packet(&mut pkt_buf).expect("pull MJPEG packet") {
            let pkt = EncodedPacket {
                data: &pkt_buf,
                pts: meta.pts,
                dts: meta.dts,
                duration: meta.duration,
                is_keyframe: meta.is_keyframe,
            };
            mux.write_packet(sidx, &pkt, enc_cfg.time_base)
                .expect("write MJPEG packet");
        }
    }
    enc.finish().expect("finish MJPEG encoder");
    while let Some(meta) = enc.pull_packet(&mut pkt_buf).expect("drain MJPEG packet") {
        let pkt = EncodedPacket {
            data: &pkt_buf,
            pts: meta.pts,
            dts: meta.dts,
            duration: meta.duration,
            is_keyframe: meta.is_keyframe,
        };
        mux.write_packet(sidx, &pkt, enc_cfg.time_base)
            .expect("write trailing MJPEG packet");
    }
    mux.finish().expect("finish muxer");

    let mut demux = Demuxer::open(&mkv_path, &DecodeLimits::standard_4k()).expect("open demux");
    let vtrack = demux.info().first_video().expect("video track").clone();
    assert_eq!(vtrack.codec, CodecId::Video(VideoCodec::Mjpeg));
    let dec_cfg = demux
        .video_stream_config(vtrack.stream_index, DecodeLimits::standard_4k())
        .unwrap();
    let mut dec = reg.open_video_decoder(&dec_cfg).expect("MJPEG decoder");
    assert_eq!(dec.backend(), CodecBackendId::FfmpegRoyaltyFree);

    let mut out = VideoFrame {
        width: 0,
        height: 0,
        y: Vec::new(),
        u: Vec::new(),
        v: Vec::new(),
        pts: 0,
    };
    let mut decoded = Vec::new();
    while let Some(pkt) = demux.next_packet().unwrap() {
        if pkt.stream_index != vtrack.stream_index {
            continue;
        }
        dec.push_packet(&pkt.as_encoded()).unwrap();
        while dec.pull_frame_into(&mut out).unwrap() {
            decoded.push(out.clone());
        }
    }
    dec.flush().unwrap();
    while dec.pull_frame_into(&mut out).unwrap() {
        decoded.push(out.clone());
    }

    assert_eq!(decoded.len(), frames_in.len());
    for (idx, (src, dst)) in frames_in.iter().zip(decoded.iter()).enumerate() {
        assert_eq!((dst.width, dst.height), (320, 180));
        let (_mse, psnrs) = mse_and_psnr_u8(320, 180, 1, &src.y, &dst.y).unwrap();
        assert!(
            psnrs[0] >= 28.0,
            "MJPEG frame {idx} Y PSNR {:.2} dB below 28 dB floor",
            psnrs[0]
        );
        let rgba = yuv420_to_rgba8(dst, YuvSpec::BT709_LIMITED).unwrap();
        assert_eq!(read_index(&rgba, 320, 180).unwrap(), idx as u32);
    }
}

#[test]
fn flac_and_pcm_audio_roundtrips_and_22050_to_48000_resampling() {
    let tmp = TempDir::new("audio_codec");

    // 1. FLAC 48 kHz stereo lossless round-trip
    let sine_48k = generate_sine_i16_stereo(48_000, 12_000, 440.0, 880.0);
    let flac_48k_path = tmp.path.join("sine_48k.mkv");
    encode_mux_audio_to_file(
        &sine_48k,
        &flac_48k_path,
        &AudioEncodeConfig {
            codec_name: "flac".into(),
            container_format: Some("matroska".into()),
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: None,
        },
    )
    .expect("FLAC 48k encode+mux");
    let dec_48k = demux_decode_audio_from_file(&flac_48k_path, &DecodeLimits::standard_4k())
        .expect("FLAC 48k demux+decode");
    assert_eq!(dec_48k.sample_rate, 48_000);
    assert_eq!(dec_48k.channels, 2);
    assert_eq!(dec_48k.format, AudioSampleFormat::I16);
    assert_eq!(
        dec_48k.data, sine_48k.data,
        "FLAC 48kHz must be bit-exact lossless"
    );

    // 2. FLAC 22,050 Hz stereo lossless round-trip (Desktop Studio native rate)
    let sine_22k = generate_sine_i16_stereo(22_050, 6_615, 440.0, 660.0);
    let flac_22k_path = tmp.path.join("sine_22k.mkv");
    encode_mux_audio_to_file(
        &sine_22k,
        &flac_22k_path,
        &AudioEncodeConfig {
            codec_name: "flac".into(),
            container_format: Some("matroska".into()),
            sample_rate: 22_050,
            channels: 2,
            bitrate_kbps: None,
        },
    )
    .expect("FLAC 22.05k encode+mux");
    let dec_22k = demux_decode_audio_from_file(&flac_22k_path, &DecodeLimits::standard_4k())
        .expect("FLAC 22.05k demux+decode");
    assert_eq!(dec_22k.sample_rate, 22_050);
    assert_eq!(dec_22k.channels, 2);
    assert_eq!(
        dec_22k.data, sine_22k.data,
        "FLAC 22.05kHz must preserve Studio audio bit-exactly"
    );

    // 3. PCM S16LE and PCM F32LE round-trips in Matroska
    let pcm_s16_path = tmp.path.join("pcm_s16.mkv");
    encode_mux_audio_to_file(
        &sine_48k,
        &pcm_s16_path,
        &AudioEncodeConfig {
            codec_name: "pcm_s16le".into(),
            container_format: Some("matroska".into()),
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: None,
        },
    )
    .expect("PCM S16LE encode+mux");
    let dec_s16 = demux_decode_audio_from_file(&pcm_s16_path, &DecodeLimits::standard_4k())
        .expect("PCM S16LE demux+decode");
    assert_eq!(dec_s16.format, AudioSampleFormat::I16);
    assert_eq!(dec_s16.data, sine_48k.data);

    let sine_f32 = generate_sine_f32_stereo(48_000, 4_800, 330.0, 660.0);
    let pcm_f32_path = tmp.path.join("pcm_f32.mkv");
    encode_mux_audio_to_file(
        &sine_f32,
        &pcm_f32_path,
        &AudioEncodeConfig {
            codec_name: "pcm_f32le".into(),
            container_format: Some("matroska".into()),
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: None,
        },
    )
    .expect("PCM F32LE encode+mux");
    let dec_f32 = demux_decode_audio_from_file(&pcm_f32_path, &DecodeLimits::standard_4k())
        .expect("PCM F32LE demux+decode");
    assert_eq!(dec_f32.format, AudioSampleFormat::F32);
    assert_eq!(dec_f32.data, sine_f32.data);

    // 4. General libswresample 22,050 Hz -> 48,000 Hz conversion (for Opus delivery)
    let ff = FfmpegNative::global().unwrap();
    let resampled = ff
        .resample_audio_buffer(&sine_22k, 48_000, 2, AudioSampleFormat::I16)
        .expect("22050 -> 48000 Hz resample must succeed");
    assert_eq!(resampled.sample_rate, 48_000);
    assert_eq!(resampled.channels, 2);
    assert_eq!(resampled.format, AudioSampleFormat::I16);
    let expected_frames = (6_615_usize * 48_000) / 22_050; // 14,400 frames = 0.3s
    let actual_frames = resampled.frame_count();
    assert!(
        actual_frames.abs_diff(expected_frames) <= 32,
        "resampled frame count {actual_frames} too far from expected {expected_frames}"
    );
    // Verify interior waveform amplitude matches the 440 Hz / 660 Hz sine tones.
    let samples: Vec<i16> = resampled
        .data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&b| i16::from_le_bytes(b))
        .collect();
    let peak_l = samples
        .iter()
        .step_by(2)
        .map(|&s| s.unsigned_abs())
        .max()
        .unwrap();
    let peak_r = samples
        .iter()
        .skip(1)
        .step_by(2)
        .map(|&s| s.unsigned_abs())
        .max()
        .unwrap();
    assert!(
        (13_500..=14_500).contains(&peak_l) && (13_500..=14_500).contains(&peak_r),
        "unexpected resampled peak amplitudes: L={peak_l}, R={peak_r}"
    );
}

#[test]
fn in_process_synchronized_av_mux_demux_decode_roundtrip() {
    let tmp = TempDir::new("av_mux");
    let av_path = tmp.path.join("sync_ffv1_flac.mkv");

    let frames_in: Vec<VideoFrame> = (0..6_u32)
        .map(|i| generate_yuv420_frame(320, 180, i))
        .collect();
    let audio_in = generate_sine_i16_stereo(48_000, 9_600, 440.0, 1000.0); // 0.2s = 6 frames @ 30fps

    encode_mux_av_to_file(
        &frames_in,
        &audio_in,
        &av_path,
        &EncodeConfig::default(),
        &AudioEncodeConfig::default(),
    )
    .expect("in-process FFV1 + FLAC A/V mux must succeed");

    let info = probe_file(&av_path, &DecodeLimits::standard_4k()).expect("probe A/V mkv");
    assert_eq!(info.tracks.len(), 2, "expected 1 video + 1 audio track");
    let vtrack = info.first_video().expect("video track");
    let atrack = info.first_audio().expect("audio track");
    assert_eq!(vtrack.kind, TrackKind::Video);
    assert_eq!(vtrack.codec, CodecId::Video(VideoCodec::Ffv1));
    assert_eq!((vtrack.width, vtrack.height), (Some(320), Some(180)));
    assert_eq!(atrack.kind, TrackKind::Audio);
    assert_eq!(atrack.codec, CodecId::Audio(AudioCodec::Flac));
    assert_eq!(atrack.sample_rate, Some(48_000));
    assert_eq!(atrack.channels, Some(2));

    let mut demux = Demuxer::open(&av_path, &DecodeLimits::standard_4k()).expect("open A/V demux");
    let reg = CodecRegistry::global();
    let vcfg = demux
        .video_stream_config(vtrack.stream_index, DecodeLimits::standard_4k())
        .unwrap();
    let acfg = demux
        .audio_stream_config(atrack.stream_index, DecodeLimits::standard_4k())
        .unwrap();
    let mut vdec = reg.open_video_decoder(&vcfg).unwrap();
    let mut adec = reg.open_audio_decoder(&acfg).unwrap();
    assert_eq!(vdec.backend(), CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(adec.backend(), CodecBackendId::FfmpegRoyaltyFree);

    let mut vframe = VideoFrame {
        width: 0,
        height: 0,
        y: Vec::new(),
        u: Vec::new(),
        v: Vec::new(),
        pts: 0,
    };
    let mut achunk = AudioBuffer {
        sample_rate: 48_000,
        channels: 2,
        format: AudioSampleFormat::I16,
        data: Vec::new(),
    };
    let mut decoded_video = Vec::new();
    let mut decoded_audio_bytes = Vec::new();

    while let Some(pkt) = demux.next_packet().unwrap() {
        if pkt.stream_index == vtrack.stream_index {
            vdec.push_packet(&pkt.as_encoded()).unwrap();
            while vdec.pull_frame_into(&mut vframe).unwrap() {
                decoded_video.push(vframe.clone());
            }
        } else if pkt.stream_index == atrack.stream_index {
            adec.push_packet(&pkt.as_encoded()).unwrap();
            while adec.pull_audio(&mut achunk).unwrap() {
                decoded_audio_bytes.extend_from_slice(&achunk.data);
            }
        }
    }
    vdec.flush().unwrap();
    while vdec.pull_frame_into(&mut vframe).unwrap() {
        decoded_video.push(vframe.clone());
    }
    adec.flush().unwrap();
    while adec.pull_audio(&mut achunk).unwrap() {
        decoded_audio_bytes.extend_from_slice(&achunk.data);
    }

    assert_eq!(decoded_video.len(), frames_in.len());
    for (idx, (src, dst)) in frames_in.iter().zip(decoded_video.iter()).enumerate() {
        assert_eq!(dst.y, src.y);
        assert_eq!(dst.u, src.u);
        assert_eq!(dst.v, src.v);
        let rgba = yuv420_to_rgba8(dst, YuvSpec::BT709_LIMITED).unwrap();
        assert_eq!(read_index(&rgba, 320, 180).unwrap(), idx as u32);
    }
    assert_eq!(
        decoded_audio_bytes, audio_in.data,
        "A/V muxed FLAC audio must decode bit-exactly"
    );
}

#[test]
fn decode_limits_and_corrupt_bitstream_are_handled_safely() {
    let tmp = TempDir::new("limits");
    let mkv_path = tmp.path.join("limits_ffv1_flac.mkv");
    let frames: Vec<VideoFrame> = (0..4_u32)
        .map(|i| generate_yuv420_frame(160, 120, i))
        .collect();
    let audio = generate_sine_i16_stereo(48_000, 4_800, 440.0, 440.0);
    encode_mux_av_to_file(
        &frames,
        &audio,
        &mkv_path,
        &EncodeConfig::default(),
        &AudioEncodeConfig::default(),
    )
    .unwrap();

    // 1. max_width enforced at stream config / decoder open
    let narrow_limits = DecodeLimits {
        max_width: 64,
        ..DecodeLimits::standard_4k()
    };
    let demux = Demuxer::open(&mkv_path, &DecodeLimits::standard_4k()).unwrap();
    let v_idx = demux.info().first_video().unwrap().stream_index;
    assert!(matches!(
        demux.video_stream_config(v_idx, narrow_limits),
        Err(ContainerError::LimitsExceeded(_))
    ));

    // 2. max_frames enforced during decode
    let two_frame_limits = DecodeLimits {
        max_frames: 2,
        ..DecodeLimits::standard_4k()
    };
    let mut demux2 = Demuxer::open(&mkv_path, &two_frame_limits).unwrap();
    let vcfg2 = demux2.video_stream_config(v_idx, two_frame_limits).unwrap();
    let mut vdec = CodecRegistry::global().open_video_decoder(&vcfg2).unwrap();
    let mut out = VideoFrame {
        width: 0,
        height: 0,
        y: Vec::new(),
        u: Vec::new(),
        v: Vec::new(),
        pts: 0,
    };
    let mut hit_limit = false;
    while let Some(pkt) = demux2.next_packet().unwrap() {
        if pkt.stream_index != v_idx {
            continue;
        }
        vdec.push_packet(&pkt.as_encoded()).unwrap();
        loop {
            match vdec.pull_frame_into(&mut out) {
                Ok(true) => {}
                Ok(false) => break,
                Err(CodecError::LimitsExceeded(_)) => {
                    hit_limit = true;
                    break;
                }
                Err(other) => panic!("unexpected error: {other:?}"),
            }
        }
        if hit_limit {
            break;
        }
    }
    assert!(
        hit_limit,
        "max_frames=2 must trigger CodecError::LimitsExceeded"
    );

    // 3. Audio max_sample_rate enforced
    let low_sr_limits = DecodeLimits {
        max_sample_rate: 16_000,
        ..DecodeLimits::standard_4k()
    };
    let a_idx = demux.info().first_audio().unwrap().stream_index;
    assert!(matches!(
        demux.audio_stream_config(a_idx, low_sr_limits),
        Err(ContainerError::LimitsExceeded(_))
    ));

    // 4. Corrupt packets do not panic in FFV1 or FLAC decoders
    let reg = CodecRegistry::global();
    let mut cor_vdec = reg
        .open_video_decoder(&VideoStreamConfig::decode(
            VideoCodec::Ffv1,
            160,
            120,
            DecodeLimits::standard_4k(),
        ))
        .unwrap();
    let garbage = [0xDE_u8, 0xAD, 0xBE, 0xEF, 0x00, 0x11, 0x22, 0x33];
    let bad_pkt = EncodedPacket {
        data: &garbage,
        pts: 0,
        dts: Some(0),
        duration: Some(1),
        is_keyframe: true,
    };
    let _ = cor_vdec.push_packet(&bad_pkt);
    let _ = cor_vdec.pull_frame_into(&mut out);

    let mut cor_adec = reg
        .open_audio_decoder(&AudioStreamConfig::decode(
            AudioCodec::Flac,
            48_000,
            2,
            DecodeLimits::standard_4k(),
        ))
        .unwrap();
    let mut aout = AudioBuffer {
        sample_rate: 48_000,
        channels: 2,
        format: AudioSampleFormat::I16,
        data: Vec::new(),
    };
    let _ = cor_adec.push_packet(&bad_pkt);
    let _ = cor_adec.pull_audio(&mut aout);
}

#[test]
fn bitstream_filters_and_ffmpeg_cli_helpers_work_honestly() {
    let ff = FfmpegNative::global().unwrap();
    for bsf_name in [
        "h264_mp4toannexb",
        "hevc_mp4toannexb",
        "aac_adtstoasc",
        "av1_metadata",
        "vp9_metadata",
    ] {
        assert!(
            ff.has_bsf(bsf_name).unwrap(),
            "expected container BSF `{bsf_name}` in staged libavcodec"
        );
    }
    assert!(matches!(
        BitstreamFilter::new(
            "definitely_missing_bsf",
            CodecId::Video(VideoCodec::H264),
            &[],
            Rational::new(1, 30),
        ),
        Err(ContainerError::InvalidInput(_))
    ));

    // Manifest-pinned ffmpeg & ffprobe CLI resolution and policy checks.
    let ffmpeg_exe = resolve_ffmpeg().expect("manifest-pinned ffmpeg must resolve");
    assert!(ffmpeg_exe.is_file());
    let ffprobe_exe = resolve_ffprobe().expect("manifest-pinned ffprobe must resolve");
    assert!(ffprobe_exe.is_file());
    let (name, ver) = ffmpeg_version_info().expect("ffmpeg_version_info must succeed");
    assert_eq!(name, EXPECTED_LIBRARY_NAME);
    assert!(ver.starts_with(EXPECTED_MAJOR_MINOR));

    let missing_root = std::env::temp_dir().join("broadsword_nonexistent_ffmpeg_cli_root");
    assert!(matches!(
        resolve_ffmpeg_in_root(&missing_root),
        Err(FfmpegCliError::MissingLibrary(_))
    ));
    assert!(matches!(
        validate_ffmpeg_version_output(
            "ffmpeg version n9.1 Copyright\nconfiguration: --enable-gpl\n"
        ),
        Err(FfmpegCliError::MissingLibrary(_))
    ));
    assert!(matches!(
        validate_ffmpeg_version_output(
            "ffmpeg version 7.1 Copyright\nconfiguration: --enable-shared\n"
        ),
        Err(FfmpegCliError::MissingLibrary(_))
    ));
}

#[test]
fn temporary_ffmpeg_bundled_legacy_and_mp4toannexb_bsf_roundtrip() {
    let reg = CodecRegistry::probe_with(CodecPolicy::default());
    // This test verifies the temporary WP-2 `FfmpegBundledLegacy` fallback + `h264_mp4toannexb`
    // BSF on the pre-WP-1b staged SDK (remove this test when WP-1b deletes `FfmpegBundledLegacy`).
    // Never silently return: assert every required pre-WP-1b codec is present and open
    // `FfmpegBundledLegacy` explicitly so adding HW backends (WP-3/4/5) never masks this test.
    let ff = FfmpegNative::global().expect("staged LGPL FFmpeg must load");
    assert!(
        ff.has_encoder("libopenh264").unwrap(),
        "pre-WP-1b staged FFmpeg SDK must include `libopenh264` encoder for legacy H.264 round-trip test"
    );
    assert!(
        ff.has_decoder("h264").unwrap(),
        "pre-WP-1b staged FFmpeg SDK must include `h264` decoder for FfmpegBundledLegacy"
    );
    assert!(
        ff.has_decoder("hevc").unwrap(),
        "pre-WP-1b staged FFmpeg SDK must include `hevc` decoder for FfmpegBundledLegacy"
    );
    assert!(
        ff.has_encoder("aac").unwrap(),
        "pre-WP-1b staged FFmpeg SDK must include `aac` encoder for legacy AAC round-trip test"
    );
    assert!(
        ff.has_decoder("aac").unwrap(),
        "pre-WP-1b staged FFmpeg SDK must include `aac` decoder for FfmpegBundledLegacy"
    );

    // Keep the separate ordering check: `FfmpegBundledLegacy` must remain last in
    // `capability().attempts` for H.264, HEVC, and AAC decode.
    for codec in [
        CodecId::Video(VideoCodec::H264),
        CodecId::Video(VideoCodec::Hevc),
        CodecId::Audio(AudioCodec::Aac),
    ] {
        let cap = reg
            .capability(codec, CodecDirection::Decode)
            .expect("decode capability must be present");
        let last = cap
            .attempts
            .last()
            .expect("decode capability must record at least one backend attempt");
        assert_eq!(
            last.backend,
            CodecBackendId::FfmpegBundledLegacy,
            "FfmpegBundledLegacy must remain last in capability().attempts for {codec} decode"
        );
        assert_eq!(
            last.status,
            BackendStatus::Available { hw: false },
            "FfmpegBundledLegacy must report Available on pre-WP-1b SDK for {codec} decode"
        );
    }

    let tmp = TempDir::new("legacy_h264_bsf");
    let mp4_path = tmp.path.join("legacy_256x256.mp4");

    // Generate a 4-frame 256x256 H.264 MP4 (AVCC framing) using our own staged FFmpeg CLI.
    let frames_in: Vec<VideoFrame> = (0..4_u32)
        .map(|i| generate_yuv420_frame(256, 256, i))
        .collect();
    let raw_yuv_path = tmp.path.join("in.yuv");
    {
        let mut raw = Vec::new();
        for f in &frames_in {
            raw.extend_from_slice(&f.y);
            raw.extend_from_slice(&f.u);
            raw.extend_from_slice(&f.v);
        }
        std::fs::write(&raw_yuv_path, raw).unwrap();
    }

    let ffmpeg_exe = resolve_ffmpeg().unwrap();
    let status = Command::new(&ffmpeg_exe)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-s:v",
            "256x256",
            "-r",
            "30",
            "-i",
        ])
        .arg(&raw_yuv_path)
        .args(["-c:v", "libopenh264", "-pix_fmt", "yuv420p"])
        .arg(&mp4_path)
        .status()
        .expect("run staged ffmpeg");
    assert!(
        status.success(),
        "staged ffmpeg H.264 MP4 generation failed"
    );

    // Demux with `DemuxerOptions::annexb()` so `h264_mp4toannexb` converts AVCC -> Annex B.
    let mut demux = Demuxer::open_with_options(
        &mp4_path,
        &DecodeLimits::standard_4k(),
        DemuxerOptions::annexb(),
    )
    .expect("open MP4 with h264_mp4toannexb BSF");
    let vtrack = demux.info().first_video().expect("H.264 track").clone();
    assert_eq!(vtrack.codec, CodecId::Video(VideoCodec::H264));
    assert_eq!((vtrack.width, vtrack.height), (Some(256), Some(256)));

    let vcfg = demux
        .video_stream_config(vtrack.stream_index, DecodeLimits::standard_4k())
        .unwrap();
    let mut dec = reg
        .open_video_decoder_with_backend(CodecBackendId::FfmpegBundledLegacy, &vcfg)
        .expect("explicit FfmpegBundledLegacy H.264 decoder must open");
    assert_eq!(dec.backend(), CodecBackendId::FfmpegBundledLegacy);

    let mut out = VideoFrame {
        width: 0,
        height: 0,
        y: Vec::new(),
        u: Vec::new(),
        v: Vec::new(),
        pts: 0,
    };
    let mut decoded = Vec::new();
    let mut saw_annexb_start_code = false;
    while let Some(pkt) = demux.next_packet().unwrap() {
        if pkt.stream_index != vtrack.stream_index {
            continue;
        }
        if pkt.data.starts_with(&[0, 0, 0, 1]) || pkt.data.starts_with(&[0, 0, 1]) {
            saw_annexb_start_code = true;
        }
        dec.push_packet(&pkt.as_encoded()).unwrap();
        while dec.pull_frame_into(&mut out).unwrap() {
            decoded.push(out.clone());
        }
    }
    dec.flush().unwrap();
    while dec.pull_frame_into(&mut out).unwrap() {
        decoded.push(out.clone());
    }

    assert!(
        saw_annexb_start_code,
        "DemuxerOptions::annexb() must convert MP4 AVCC packets to Annex B start codes"
    );
    assert_eq!(decoded.len(), frames_in.len());
    for (idx, dst) in decoded.iter().enumerate() {
        assert_eq!((dst.width, dst.height), (256, 256));
        let rgba = yuv420_to_rgba8(dst, YuvSpec::BT709_LIMITED).unwrap();
        assert_eq!(read_index(&rgba, 256, 256).unwrap(), idx as u32);
    }

    // Verify explicit `FfmpegBundledLegacy` HEVC decoder opens, and explicit targeting of
    // `FfmpegRoyaltyFree` for patent-encumbered H.264 fails honestly with `Unavailable`.
    let hevc_cfg =
        VideoStreamConfig::decode(VideoCodec::Hevc, 256, 256, DecodeLimits::standard_4k());
    let mut hevc_dec = reg
        .open_video_decoder_with_backend(CodecBackendId::FfmpegBundledLegacy, &hevc_cfg)
        .expect("explicit FfmpegBundledLegacy HEVC decoder must open");
    assert_eq!(hevc_dec.backend(), CodecBackendId::FfmpegBundledLegacy);
    hevc_dec.flush().unwrap();

    let disallowed = reg
        .open_video_decoder_with_backend(CodecBackendId::FfmpegRoyaltyFree, &vcfg)
        .err()
        .expect("FfmpegRoyaltyFree must refuse H.264 decode");
    assert!(
        matches!(
            disallowed,
            CodecError::Unavailable { ref attempts, .. }
                if attempts.len() == 1
                    && attempts[0].backend == CodecBackendId::FfmpegRoyaltyFree
                    && attempts[0].status == BackendStatus::DisabledByPolicy
        ),
        "expected DisabledByPolicy for FfmpegRoyaltyFree H.264 decode, got {disallowed:?}"
    );

    // Always verify temporary `FfmpegBundledLegacy` AAC audio decode explicitly.
    let wav_path = tmp.path.join("sine_in.wav");
    let aac_mp4 = tmp.path.join("sine_aac.mp4");
    let sine = generate_sine_i16_stereo(48_000, 9_600, 440.0, 440.0);
    let wav_bytes = mediaio::wav::encode_wav(&sine).unwrap();
    std::fs::write(&wav_path, wav_bytes).unwrap();

    let status = Command::new(&ffmpeg_exe)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(&wav_path)
        .args(["-c:a", "aac", "-b:a", "128k"])
        .arg(&aac_mp4)
        .status()
        .expect("run staged ffmpeg for AAC");
    assert!(status.success(), "staged ffmpeg AAC MP4 generation failed");

    let mut a_demux = Demuxer::open(&aac_mp4, &DecodeLimits::standard_4k()).unwrap();
    let atrack = a_demux.info().first_audio().expect("AAC track").clone();
    assert_eq!(atrack.codec, CodecId::Audio(AudioCodec::Aac));
    let acfg = a_demux
        .audio_stream_config(atrack.stream_index, DecodeLimits::standard_4k())
        .unwrap();
    let mut adec = reg
        .open_audio_decoder_with_backend(CodecBackendId::FfmpegBundledLegacy, &acfg)
        .expect("explicit FfmpegBundledLegacy AAC decoder must open");
    assert_eq!(adec.backend(), CodecBackendId::FfmpegBundledLegacy);

    let mut chunk = AudioBuffer {
        sample_rate: 48_000,
        channels: 2,
        format: AudioSampleFormat::F32,
        data: Vec::new(),
    };
    let mut decoded_frames = 0_usize;
    while let Some(pkt) = a_demux.next_packet().unwrap() {
        if pkt.stream_index != atrack.stream_index {
            continue;
        }
        adec.push_packet(&pkt.as_encoded()).unwrap();
        while adec.pull_audio(&mut chunk).unwrap() {
            decoded_frames += chunk.frame_count();
        }
    }
    adec.flush().unwrap();
    while adec.pull_audio(&mut chunk).unwrap() {
        decoded_frames += chunk.frame_count();
    }
    assert!(
        decoded_frames >= 8_000,
        "expected >= 8000 decoded AAC frames, got {decoded_frames}"
    );
}
