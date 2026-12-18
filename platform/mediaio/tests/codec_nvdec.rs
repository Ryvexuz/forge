//! WP-3 NVDEC backend tests (CODEC-design.md §2.5, §3.2).
//!
//! Hardware presence is decided independently of `NvdecBackend`: an NVIDIA device node
//! (`/dev/nvidia0` or `/dev/nvidiactl`) AND the driver's `libnvcuvid.so.1` on disk. When both
//! exist, every probe/decode failure fails the test and every decode asserts
//! `decoder.backend() == CodecBackendId::Nvdec` (never passing via `FfmpegBundledLegacy`).
//! Only when either is absent do tests print `HARDWARE_ABSENT` — after verifying that the
//! registry reports NVDEC honestly unavailable.
//!
//! GAP3-02 adds live AV1 hardware decode of the royalty-free NVENC fixtures
//! (`pattern_256x256_4f.ivf` raw OBUs and `pattern_256x256_4f_av1.mp4` with `av1C`): frame
//! count, monotonic PTS, `read_index`, PSNR, buffer reuse, `DecodeLimits`, NVDEC caps, and
//! corrupt/truncated OBU safety.

#[cfg(target_os = "linux")]
mod linux {
    use std::path::{Path, PathBuf};

    use mediaio::codec::{
        BackendStatus, CodecBackendId, CodecDirection, CodecError, CodecId, CodecPolicy,
        CodecRegistry, EncodedPacket, VideoCodec, VideoDecoder, VideoStreamConfig,
    };
    use mediaio::container::{Demuxer, DemuxerOptions};
    use mediaio::ffmpeg_native::FfmpegNative;
    use mediaio::limits::DecodeLimits;
    use mediaio::pattern::{generate_yuv420_frame, read_index};
    use mediaio::video::VideoFrame;
    use mediaio::yuv::{YuvSpec, yuv420_to_rgba8};

    const W: u32 = 256;
    const H: u32 = 256;
    const FRAMES: usize = 4;
    const MIN_PSNR_DB: f64 = 30.0;

    const NVCUVID_DIRS: [&str; 4] = [
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib64",
        "/usr/lib",
        "/usr/lib/aarch64-linux-gnu",
    ];

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("codec")
            .join(name)
    }

    /// Independent raw OS check (never consults the backend under test).
    fn nvidia_hardware() -> Result<PathBuf, String> {
        let device = ["/dev/nvidia0", "/dev/nvidiactl"]
            .into_iter()
            .find(|p| Path::new(p).exists());
        let lib = NVCUVID_DIRS
            .iter()
            .map(|d| Path::new(d).join("libnvcuvid.so.1"))
            .find(|p| p.exists());
        match (device, lib) {
            (Some(_), Some(lib)) => Ok(lib),
            (None, _) => Err("no /dev/nvidia0 or /dev/nvidiactl device node".into()),
            (_, None) => Err("no libnvcuvid.so.1 in the system library directories".into()),
        }
    }

    fn default_registry() -> CodecRegistry {
        CodecRegistry::probe_with(CodecPolicy::default())
    }

    /// Returns `true` when NVIDIA hardware is present. When absent, verifies the registry
    /// reports NVDEC honestly unavailable and prints `HARDWARE_ABSENT`.
    fn hardware_or_verify_absent(test: &str) -> bool {
        match nvidia_hardware() {
            Ok(_) => true,
            Err(reason) => {
                let reg = default_registry();
                let cap = reg
                    .capability(CodecId::Video(VideoCodec::H264), CodecDirection::Decode)
                    .expect("H.264 decode capability");
                let nv = cap
                    .attempts
                    .iter()
                    .find(|a| a.backend == CodecBackendId::Nvdec)
                    .expect("NVDEC must be attempted for H.264 decode");
                assert!(
                    !matches!(nv.status, BackendStatus::Available { .. }),
                    "NVDEC claims availability without NVIDIA hardware: {nv:?}"
                );
                assert_ne!(cap.selected, Some(CodecBackendId::Nvdec));
                let err = reg
                    .open_video_decoder_with_backend(
                        CodecBackendId::Nvdec,
                        &VideoStreamConfig::decode(
                            VideoCodec::H264,
                            W,
                            H,
                            DecodeLimits::standard_4k(),
                        ),
                    )
                    .err()
                    .expect("NVDEC must not open without hardware");
                assert!(matches!(err, CodecError::Unavailable { .. }), "{err:?}");
                eprintln!("HARDWARE_ABSENT: {test}: {reason}; verified NVDEC reports unavailable");
                false
            }
        }
    }

    fn blank_frame() -> VideoFrame {
        VideoFrame {
            width: 0,
            height: 0,
            y: Vec::new(),
            u: Vec::new(),
            v: Vec::new(),
            pts: 0,
        }
    }

    fn preallocated_frame() -> VideoFrame {
        let (cw, ch) = VideoFrame::chroma_dimensions(W, H);
        VideoFrame {
            width: W,
            height: H,
            y: vec![0; (W * H) as usize],
            u: vec![0; (cw * ch) as usize],
            v: vec![0; (cw * ch) as usize],
            pts: 0,
        }
    }

    // -------------------------------------------------------------------------------------
    // Bitstream helpers
    // -------------------------------------------------------------------------------------

    /// Returns `(start_code_offset, payload_offset)` pairs of Annex B NAL units.
    fn nal_starts(data: &[u8]) -> Vec<(usize, usize)> {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                let sc = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
                starts.push((sc, i + 3));
                i += 3;
            } else {
                i += 1;
            }
        }
        starts
    }

    /// Splits an Annex B elementary stream into access units (one coded picture each).
    fn split_access_units(data: &[u8], hevc: bool) -> Vec<Vec<u8>> {
        let starts = nal_starts(data);
        let mut aus: Vec<Vec<u8>> = Vec::new();
        let mut current: Vec<u8> = Vec::new();
        let mut current_has_vcl = false;
        for (idx, &(sc, payload)) in starts.iter().enumerate() {
            let end = starts.get(idx + 1).map_or(data.len(), |&(next, _)| next);
            let nal = &data[payload..end];
            let (is_vcl, first_slice) = if hevc {
                let t = (nal[0] >> 1) & 0x3F;
                (t <= 31, t <= 31 && nal.len() > 2 && nal[2] & 0x80 != 0)
            } else {
                let t = nal[0] & 0x1F;
                (
                    (1..=5).contains(&t),
                    (1..=5).contains(&t) && nal.len() > 1 && nal[1] & 0x80 != 0,
                )
            };
            if current_has_vcl && (!is_vcl || first_slice) {
                aus.push(std::mem::take(&mut current));
                current_has_vcl = false;
            }
            current.extend_from_slice(&data[sc..end]);
            current_has_vcl |= is_vcl;
        }
        if !current.is_empty() {
            aus.push(current);
        }
        aus
    }

    struct Stream {
        label: &'static str,
        config: VideoStreamConfig,
        /// `(payload, pts)` in decode order.
        packets: Vec<(Vec<u8>, i64)>,
    }

    fn mp4_stream(label: &'static str, file: &str, annexb: bool) -> Stream {
        let limits = DecodeLimits::standard_4k();
        let options = if annexb {
            DemuxerOptions::annexb()
        } else {
            DemuxerOptions::default()
        };
        let mut demux = Demuxer::open_with_options(&fixture(file), &limits, options)
            .unwrap_or_else(|e| panic!("{label}: open demuxer: {e}"));
        let track = demux.info().first_video().expect("video track").clone();
        let config = demux
            .video_stream_config(track.stream_index, limits)
            .unwrap_or_else(|e| panic!("{label}: video_stream_config: {e}"));
        let mut packets = Vec::new();
        while let Some(pkt) = demux.next_packet().expect("next_packet") {
            if pkt.stream_index == track.stream_index {
                packets.push((pkt.data.clone(), pkt.pts));
            }
        }
        Stream {
            label,
            config,
            packets,
        }
    }

    fn annexb_stream(label: &'static str, file: &str, codec: VideoCodec) -> Stream {
        let data = std::fs::read(fixture(file)).expect("read fixture");
        let aus = split_access_units(&data, codec == VideoCodec::Hevc);
        assert_eq!(aus.len(), FRAMES, "{label}: access unit split");
        // Unknown dimensions (0x0): NVDEC learns geometry from the in-band sequence header.
        let config = VideoStreamConfig::decode(codec, 0, 0, DecodeLimits::standard_4k());
        Stream {
            label,
            config,
            packets: aus
                .into_iter()
                .zip(0_i64..)
                .map(|(au, i)| (au, i * 3000))
                .collect(),
        }
    }

    fn all_streams() -> Vec<Stream> {
        vec![
            mp4_stream("pattern_256x256_4f.mp4", "pattern_256x256_4f.mp4", true),
            mp4_stream(
                "pattern_256x256_4f_hevc.mp4",
                "pattern_256x256_4f_hevc.mp4",
                true,
            ),
            annexb_stream(
                "pattern_256x256_4f.h264",
                "pattern_256x256_4f.h264",
                VideoCodec::H264,
            ),
            annexb_stream(
                "pattern_256x256_4f.h265",
                "pattern_256x256_4f.h265",
                VideoCodec::Hevc,
            ),
        ]
    }

    // -------------------------------------------------------------------------------------
    // GAP3-02 AV1 helpers (IVF container + low-overhead OBU stream)
    // -------------------------------------------------------------------------------------

    const OBU_SEQUENCE_HEADER: u8 = 1;
    const OBU_TEMPORAL_DELIMITER: u8 = 2;
    const OBU_FRAME: u8 = 6;

    /// A parsed IVF file: `(width, height, (rate, scale), [(pts, temporal_unit)])`.
    type Ivf = (u16, u16, (u32, u32), Vec<(i64, Vec<u8>)>);

    fn parse_ivf(data: &[u8]) -> Ivf {
        assert!(data.len() >= 32, "IVF shorter than its 32-byte header");
        assert_eq!(&data[0..4], b"DKIF", "IVF signature");
        assert_eq!(u16::from_le_bytes([data[4], data[5]]), 0, "IVF version");
        let header_len = usize::from(u16::from_le_bytes([data[6], data[7]]));
        assert_eq!(header_len, 32, "IVF header size");
        assert_eq!(&data[8..12], b"AV01", "IVF FourCC");
        let le32 = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let width = u16::from_le_bytes([data[12], data[13]]);
        let height = u16::from_le_bytes([data[14], data[15]]);
        let timebase = (le32(16), le32(20));
        let declared_frames = le32(24) as usize;
        let mut frames = Vec::new();
        let mut pos = header_len;
        while pos < data.len() {
            assert!(pos + 12 <= data.len(), "truncated IVF frame header");
            let size = le32(pos) as usize;
            let pts = i64::from_le_bytes(data[pos + 4..pos + 12].try_into().unwrap());
            pos += 12;
            assert!(pos + size <= data.len(), "IVF frame overruns the file");
            frames.push((pts, data[pos..pos + size].to_vec()));
            pos += size;
        }
        assert_eq!(frames.len(), declared_frames, "IVF header frame count");
        (width, height, timebase, frames)
    }

    /// Returns `(obu_type, header_offset, payload_range)` for each OBU in a temporal unit.
    fn obus(data: &[u8]) -> Vec<(u8, usize, std::ops::Range<usize>)> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < data.len() {
            let header = data[pos];
            assert_eq!(header & 0x80, 0, "OBU forbidden bit at byte {pos}");
            assert_ne!(header & 0x02, 0, "OBU without size field at byte {pos}");
            let obu_type = (header >> 3) & 0x0F;
            let mut p = pos + 1 + usize::from(header & 0x04 != 0);
            let mut size = 0_usize;
            for i in 0.. {
                let b = data[p];
                p += 1;
                size |= usize::from(b & 0x7F) << (7 * i);
                if b & 0x80 == 0 {
                    break;
                }
            }
            assert!(p + size <= data.len(), "OBU overruns its temporal unit");
            out.push((obu_type, pos, p..p + size));
            pos = p + size;
        }
        out
    }

    /// AV1 fixture packets from the raw IVF (unknown 0x0 geometry, no extradata: NVDEC learns
    /// everything from the in-band sequence header OBU).
    fn ivf_stream(label: &'static str) -> Stream {
        let data = std::fs::read(fixture("pattern_256x256_4f.ivf")).expect("read IVF fixture");
        let (w, h, timebase, frames) = parse_ivf(&data);
        assert_eq!((u32::from(w), u32::from(h)), (W, H), "{label}: IVF size");
        assert_eq!(timebase, (30, 1), "{label}: IVF timebase");
        assert_eq!(frames.len(), FRAMES, "{label}: IVF frame count");
        for (pts, tu) in &frames {
            assert_eq!(
                obus(tu).first().map(|o| o.0),
                Some(OBU_TEMPORAL_DELIMITER),
                "{label}: IVF temporal unit {pts} must open with a temporal delimiter"
            );
        }
        let mut config =
            VideoStreamConfig::decode(VideoCodec::Av1, 0, 0, DecodeLimits::standard_4k());
        config.time_base = mediaio::codec::Rational::new(1, 30);
        Stream {
            label,
            config,
            packets: frames.into_iter().map(|(pts, tu)| (tu, pts)).collect(),
        }
    }

    fn av1_streams() -> Vec<Stream> {
        vec![
            mp4_stream(
                "pattern_256x256_4f_av1.mp4 (av1C)",
                "pattern_256x256_4f_av1.mp4",
                false,
            ),
            ivf_stream("pattern_256x256_4f.ivf (raw OBU)"),
        ]
    }

    fn assert_av1c(stream: &Stream) {
        let label = stream.label;
        let av1c = &stream.config.extradata;
        assert!(
            av1c.len() > 4,
            "{label}: av1C record missing ({} bytes)",
            av1c.len()
        );
        assert_eq!(av1c[0], 0x81, "{label}: av1C marker=1, version=1");
        assert_eq!(av1c[1] >> 5, 0, "{label}: av1C seq_profile (Main)");
        let config_obus = obus(&av1c[4..]);
        assert_eq!(
            config_obus.first().map(|o| o.0),
            Some(OBU_SEQUENCE_HEADER),
            "{label}: av1C configOBUs must carry the sequence header"
        );
        assert_eq!((stream.config.width, stream.config.height), (W, H));
    }

    // -------------------------------------------------------------------------------------
    // Decode + verification helpers
    // -------------------------------------------------------------------------------------

    fn push(dec: &mut dyn VideoDecoder, data: &[u8], pts: i64) -> Result<(), CodecError> {
        dec.push_packet(&EncodedPacket {
            data,
            pts,
            dts: None,
            duration: None,
            is_keyframe: false,
        })
    }

    /// Decodes all packets plus a flush, asserting `pull_frame_into` reuses `out`'s buffers.
    fn decode_all(dec: &mut dyn VideoDecoder, stream: &Stream) -> Vec<VideoFrame> {
        let label = stream.label;
        let mut out = preallocated_frame();
        let ptrs = (out.y.as_ptr(), out.u.as_ptr(), out.v.as_ptr());
        let mut frames = Vec::new();
        let mut drain = |dec: &mut dyn VideoDecoder, frames: &mut Vec<VideoFrame>| {
            while dec
                .pull_frame_into(&mut out)
                .unwrap_or_else(|e| panic!("{label}: pull_frame_into: {e}"))
            {
                assert_eq!(
                    (out.y.as_ptr(), out.u.as_ptr(), out.v.as_ptr()),
                    ptrs,
                    "{label}: pull_frame_into must reuse the caller's preallocated planes"
                );
                frames.push(out.clone());
            }
        };
        for (data, pts) in &stream.packets {
            push(dec, data, *pts).unwrap_or_else(|e| panic!("{label}: push_packet: {e}"));
            drain(dec, &mut frames);
        }
        dec.flush()
            .unwrap_or_else(|e| panic!("{label}: flush: {e}"));
        drain(dec, &mut frames);
        frames
    }

    fn psnr(a: &VideoFrame, b: &VideoFrame) -> f64 {
        let mut se = 0_f64;
        let mut n = 0_usize;
        for (pa, pb) in [(&a.y, &b.y), (&a.u, &b.u), (&a.v, &b.v)] {
            assert_eq!(pa.len(), pb.len());
            se += pa
                .iter()
                .zip(pb.iter())
                .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
                .sum::<f64>();
            n += pa.len();
        }
        let mse = se / n as f64;
        if mse == 0.0 {
            f64::INFINITY
        } else {
            10.0 * (255.0_f64 * 255.0 / mse).log10()
        }
    }

    fn verify_frames(stream: &Stream, frames: &[VideoFrame]) {
        let label = stream.label;
        assert_eq!(frames.len(), FRAMES, "{label}: decoded frame count");
        let mut expected_pts: Vec<i64> = stream.packets.iter().map(|(_, p)| *p).collect();
        expected_pts.sort_unstable();
        let mut indices = Vec::new();
        for (i, f) in frames.iter().enumerate() {
            assert_eq!((f.width, f.height), (W, H), "{label}: frame {i} size");
            assert!(f.is_valid_layout(), "{label}: frame {i} plane layout");
            if i > 0 {
                assert!(
                    f.pts > frames[i - 1].pts,
                    "{label}: non-monotonic PTS {} after {}",
                    f.pts,
                    frames[i - 1].pts
                );
            }
            assert_eq!(f.pts, expected_pts[i], "{label}: frame {i} PTS");
            let rgba = yuv420_to_rgba8(f, YuvSpec::BT709_LIMITED).expect("yuv420_to_rgba8");
            indices.push(
                read_index(&rgba, W, H).unwrap_or_else(|e| panic!("{label}: read_index: {e}")),
            );
            let reference = generate_yuv420_frame(W, H, i as u32);
            let db = psnr(f, &reference);
            assert!(
                db > MIN_PSNR_DB,
                "{label}: frame {i} PSNR {db:.2} dB <= {MIN_PSNR_DB} dB"
            );
        }
        assert_eq!(indices, [0, 1, 2, 3], "{label}: pattern indices");
    }

    fn open_nvdec(config: &VideoStreamConfig) -> Box<dyn VideoDecoder> {
        let dec = default_registry()
            .open_video_decoder_with_backend(CodecBackendId::Nvdec, config)
            .unwrap_or_else(|e| panic!("NVDEC open failed on NVIDIA hardware: {e}"));
        assert_eq!(dec.backend(), CodecBackendId::Nvdec);
        dec
    }

    // -------------------------------------------------------------------------------------
    // Tests
    // -------------------------------------------------------------------------------------

    #[test]
    fn nvdec_probe_matches_independent_hardware_detection() {
        if !hardware_or_verify_absent("nvdec_probe_matches_independent_hardware_detection") {
            return;
        }
        let reg = default_registry();
        for codec in [
            VideoCodec::H264,
            VideoCodec::Hevc,
            VideoCodec::Vp9,
            VideoCodec::Av1,
        ] {
            let cap = reg
                .capability(CodecId::Video(codec), CodecDirection::Decode)
                .expect("decode capability");
            assert_eq!(
                cap.attempts[0].backend,
                CodecBackendId::Nvdec,
                "{codec}: NVDEC must be probed first on Linux"
            );
            let nv = &cap.attempts[0];
            match codec {
                // The WP-F1 fixtures require NVDEC H.264/HEVC on this NVIDIA host.
                VideoCodec::H264 | VideoCodec::Hevc => {
                    assert_eq!(
                        nv.status,
                        BackendStatus::Available { hw: true },
                        "{codec}: {nv:?}"
                    );
                }
                _ => assert!(
                    matches!(
                        nv.status,
                        BackendStatus::Available { hw: true } | BackendStatus::UnsupportedProfile
                    ),
                    "{codec}: NVDEC probe must succeed or report the GPU's caps honestly: {nv:?}"
                ),
            }
            if nv.status == (BackendStatus::Available { hw: true }) {
                assert_eq!(cap.selected, Some(CodecBackendId::Nvdec), "{codec}");
                let version = nv.version.as_deref().expect("NVDEC version");
                assert!(version.starts_with("nvdec"), "{version}");
                let (backend, _) = reg
                    .backend_version(CodecId::Video(codec), CodecDirection::Decode)
                    .expect("backend_version");
                assert_eq!(backend, CodecBackendId::Nvdec);
            } else {
                assert_ne!(cap.selected, Some(CodecBackendId::Nvdec), "{codec}");
            }
        }

        // NVDEC is decode-only and never attempted for encode, audio, or SW-only codecs.
        for cap in reg.capabilities() {
            let nvdec_eligible = cap.direction == CodecDirection::Decode
                && matches!(
                    cap.codec,
                    CodecId::Video(
                        VideoCodec::H264 | VideoCodec::Hevc | VideoCodec::Vp9 | VideoCodec::Av1
                    )
                );
            if !nvdec_eligible {
                assert!(
                    cap.attempts
                        .iter()
                        .all(|a| a.backend != CodecBackendId::Nvdec),
                    "{} {}: NVDEC must not be attempted",
                    cap.codec,
                    cap.direction
                );
            }
        }

        // `force_software_ffmpeg` keeps VP9/AV1 on FfmpegRoyaltyFree, skipping NVDEC.
        let sw = CodecRegistry::probe_with(CodecPolicy {
            force_software_ffmpeg: true,
            allow_cisco_openh264: false,
        });
        for codec in [VideoCodec::Vp9, VideoCodec::Av1] {
            let cap = sw
                .capability(CodecId::Video(codec), CodecDirection::Decode)
                .unwrap();
            assert!(
                cap.attempts
                    .iter()
                    .all(|a| a.backend != CodecBackendId::Nvdec)
            );
        }
    }

    #[test]
    fn nvdec_decodes_wp_f1_fixtures_via_codec_registry() {
        if !hardware_or_verify_absent("nvdec_decodes_wp_f1_fixtures_via_codec_registry") {
            return;
        }
        let reg = default_registry();
        for stream in all_streams() {
            // Hardware-first selection through the registry (no explicit backend pinning).
            let mut dec = reg
                .open_video_decoder(&stream.config)
                .unwrap_or_else(|e| panic!("{}: open_video_decoder: {e}", stream.label));
            assert_eq!(
                dec.backend(),
                CodecBackendId::Nvdec,
                "{}: registry must select NVDEC on NVIDIA hardware",
                stream.label
            );
            let frames = decode_all(dec.as_mut(), &stream);
            verify_frames(&stream, &frames);
        }
    }

    #[test]
    fn nvdec_decodes_length_prefixed_mp4_packets_with_avcc_hvcc_extradata() {
        if !hardware_or_verify_absent("nvdec_decodes_length_prefixed_mp4_packets") {
            return;
        }
        for (label, file) in [
            ("pattern_256x256_4f.mp4 (avcC)", "pattern_256x256_4f.mp4"),
            (
                "pattern_256x256_4f_hevc.mp4 (hvcC)",
                "pattern_256x256_4f_hevc.mp4",
            ),
        ] {
            let stream = mp4_stream(label, file, false);
            assert_eq!(
                stream.config.extradata.first(),
                Some(&1),
                "{label}: raw MP4 demux must expose an ISO/IEC 14496-15 configuration record"
            );
            let mut dec = open_nvdec(&stream.config);
            let frames = decode_all(dec.as_mut(), &stream);
            verify_frames(&stream, &frames);
        }
    }

    #[test]
    fn nvdec_flush_allows_reuse_and_decoder_is_send() {
        if !hardware_or_verify_absent("nvdec_flush_allows_reuse_and_decoder_is_send") {
            return;
        }
        let stream = mp4_stream("pattern_256x256_4f.mp4", "pattern_256x256_4f.mp4", true);
        let mut dec = open_nvdec(&stream.config);
        let first = decode_all(dec.as_mut(), &stream);
        verify_frames(&stream, &first);
        // Decode the same stream again after flush on another thread.
        let handle = std::thread::spawn(move || {
            let frames = decode_all(dec.as_mut(), &stream);
            verify_frames(&stream, &frames);
            // Pulling from a drained decoder yields nothing.
            assert!(!dec.pull_frame_into(&mut blank_frame()).unwrap());
        });
        handle.join().expect("decode thread");

        // Dropping a decoder mid-stream (pending frames, no flush) is clean.
        let stream = mp4_stream(
            "pattern_256x256_4f_hevc.mp4",
            "pattern_256x256_4f_hevc.mp4",
            true,
        );
        let mut dec = open_nvdec(&stream.config);
        for (data, pts) in stream.packets.iter().take(2) {
            push(dec.as_mut(), data, *pts).expect("push");
        }
        drop(dec);
    }

    #[test]
    fn nvdec_enforces_decode_limits_and_decoder_caps() {
        if !hardware_or_verify_absent("nvdec_enforces_decode_limits_and_decoder_caps") {
            return;
        }
        let reg = default_registry();
        let narrow = DecodeLimits {
            max_width: 128,
            ..DecodeLimits::standard_4k()
        };

        // Declared dimensions beyond DecodeLimits are refused before any NVDEC work.
        let err = reg
            .open_video_decoder_with_backend(
                CodecBackendId::Nvdec,
                &VideoStreamConfig::decode(VideoCodec::H264, W, H, narrow),
            )
            .err()
            .expect("256x256 exceeds max_width 128");
        assert!(matches!(err, CodecError::LimitsExceeded(_)), "{err:?}");

        // In-band sequence headers are checked against DecodeLimits by the backend itself.
        for (label, file, codec) in [
            ("h264", "pattern_256x256_4f.h264", VideoCodec::H264),
            ("h265", "pattern_256x256_4f.h265", VideoCodec::Hevc),
        ] {
            let stream = annexb_stream("limits", file, codec);
            let mut dec = open_nvdec(&VideoStreamConfig::decode(codec, 0, 0, narrow));
            let mut saw_limits = false;
            for (data, pts) in &stream.packets {
                match push(dec.as_mut(), data, *pts) {
                    Err(CodecError::LimitsExceeded(_)) => saw_limits = true,
                    Err(e) => panic!("{label}: unexpected error {e}"),
                    Ok(()) => {}
                }
            }
            match dec.flush() {
                Err(CodecError::LimitsExceeded(_)) => saw_limits = true,
                Err(e) => panic!("{label}: unexpected flush error {e}"),
                Ok(()) => {}
            }
            assert!(
                saw_limits,
                "{label}: in-band 256x256 must violate max_width 128"
            );
            assert!(
                !dec.pull_frame_into(&mut blank_frame()).unwrap(),
                "{label}: no frame may be produced beyond DecodeLimits"
            );
        }

        // `max_frames` caps the number of produced pictures.
        let stream = annexb_stream("max_frames", "pattern_256x256_4f.h264", VideoCodec::H264);
        let two = DecodeLimits {
            max_frames: 2,
            ..DecodeLimits::standard_4k()
        };
        let mut dec = open_nvdec(&VideoStreamConfig::decode(VideoCodec::H264, 0, 0, two));
        let mut produced = 0;
        let mut saw_limits = false;
        let mut out = blank_frame();
        for (data, pts) in &stream.packets {
            match push(dec.as_mut(), data, *pts) {
                Err(CodecError::LimitsExceeded(_)) => saw_limits = true,
                Err(e) => panic!("unexpected error {e}"),
                Ok(()) => {}
            }
            while dec.pull_frame_into(&mut out).unwrap() {
                produced += 1;
            }
        }
        if let Err(e) = dec.flush() {
            assert!(matches!(e, CodecError::LimitsExceeded(_)), "{e:?}");
            saw_limits = true;
        }
        while dec.pull_frame_into(&mut out).unwrap() {
            produced += 1;
        }
        assert!(saw_limits, "max_frames=2 must be reported");
        assert_eq!(produced, 2, "exactly max_frames pictures may be produced");

        // cuvidGetDecoderCaps minimums/maximums are enforced at open.
        let huge = DecodeLimits {
            max_width: 16384,
            max_height: 16384,
            max_pixels: 1 << 30,
            max_bytes: 1 << 33,
            ..DecodeLimits::standard_4k()
        };
        for (codec, w, h) in [(VideoCodec::Hevc, 64, 64), (VideoCodec::H264, 16384, 16384)] {
            let err = reg
                .open_video_decoder_with_backend(
                    CodecBackendId::Nvdec,
                    &VideoStreamConfig::decode(codec, w, h, huge),
                )
                .err()
                .unwrap_or_else(|| panic!("{codec} {w}x{h} is outside NVDEC caps"));
            assert!(
                matches!(err, CodecError::UnsupportedProfile(ref m) if m.contains("cuvidGetDecoderCaps")),
                "{codec} {w}x{h}: {err:?}"
            );
        }

        // Through the registry, an out-of-caps stream falls back past NVDEC with the attempt
        // recorded: to VA-API when this host has a VA driver for HEVC (registry order Nvdec →
        // VaApi → FfmpegBundledLegacy), else pre-WP-1b to the bundled legacy decoder.
        let small_hevc =
            VideoStreamConfig::decode(VideoCodec::Hevc, 64, 64, DecodeLimits::standard_4k());
        let ff = FfmpegNative::global().expect("staged LGPL FFmpeg must load");
        let hevc_cap = reg
            .capability(CodecId::Video(VideoCodec::Hevc), CodecDirection::Decode)
            .expect("HEVC decode capability");
        let vaapi_available = hevc_cap.attempts.iter().any(|a| {
            a.backend == CodecBackendId::VaApi
                && matches!(a.status, BackendStatus::Available { .. })
        });
        match reg.open_video_decoder(&small_hevc) {
            Ok(dec) => match dec.backend() {
                CodecBackendId::VaApi => assert!(vaapi_available, "VA-API opened unprobed"),
                CodecBackendId::FfmpegBundledLegacy => assert!(ff.has_decoder("hevc").unwrap()),
                other => panic!("64x64 HEVC must fall back past NVDEC, got {other}"),
            },
            Err(CodecError::Unavailable { attempts, .. }) => {
                let nv = attempts
                    .iter()
                    .find(|a| a.backend == CodecBackendId::Nvdec)
                    .expect("NVDEC attempt recorded");
                assert!(nv.detail.contains("cuvidGetDecoderCaps"), "{nv:?}");
            }
            Err(e) => panic!("unexpected error {e:?}"),
        }
    }

    /// Deterministic xorshift64* generator for fuzz inputs.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Pushes packets, tolerating errors, then flushes and drains. Returns produced frames.
    fn feed_tolerant(dec: &mut dyn VideoDecoder, packets: &[(Vec<u8>, i64)]) -> Vec<VideoFrame> {
        let mut out = blank_frame();
        let mut frames = Vec::new();
        for (data, pts) in packets {
            let _ = push(dec, data, *pts);
            while let Ok(true) = dec.pull_frame_into(&mut out) {
                frames.push(out.clone());
            }
        }
        let _ = dec.flush();
        while let Ok(true) = dec.pull_frame_into(&mut out) {
            frames.push(out.clone());
        }
        for f in &frames {
            assert!(
                f.is_valid_layout(),
                "corrupt input produced an invalid frame layout"
            );
            assert!(f.width <= 4096 && f.height <= 4096);
        }
        frames
    }

    #[test]
    fn nvdec_survives_corrupt_truncated_and_random_bitstreams() {
        if !hardware_or_verify_absent("nvdec_survives_corrupt_truncated_and_random_bitstreams") {
            return;
        }
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for (file, codec) in [
            ("pattern_256x256_4f.h264", VideoCodec::H264),
            ("pattern_256x256_4f.h265", VideoCodec::Hevc),
        ] {
            let clean = annexb_stream("corrupt", file, codec);
            let cfg = VideoStreamConfig::decode(codec, 0, 0, DecodeLimits::standard_4k());

            // 1. Pure random packets (with injected start codes).
            let mut dec = open_nvdec(&cfg);
            let random: Vec<(Vec<u8>, i64)> = (0..64)
                .map(|i| {
                    let len = 1 + rng.below(4096);
                    let mut data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
                    if len > 8 && i % 2 == 0 {
                        let at = rng.below(len - 4);
                        data[at..at + 4].copy_from_slice(&[0, 0, 0, 1]);
                    }
                    (data, i)
                })
                .collect();
            feed_tolerant(dec.as_mut(), &random);
            // The same decoder recovers on a clean stream after flush.
            let frames = decode_all(dec.as_mut(), &clean);
            verify_frames(&clean, &frames);

            // 2. Truncated access units (each cut in half).
            let truncated: Vec<(Vec<u8>, i64)> = clean
                .packets
                .iter()
                .map(|(d, p)| (d[..d.len() / 2].to_vec(), *p))
                .collect();
            let frames = feed_tolerant(open_nvdec(&cfg).as_mut(), &truncated);
            assert!(frames.len() <= FRAMES);

            // 3. Bit-flipped slice payloads (headers intact).
            let mut flipped = clean.packets.clone();
            for (data, _) in &mut flipped {
                let last_start = nal_starts(data).last().map_or(0, |&(_, p)| p);
                let body = last_start + 6;
                for _ in 0..16 {
                    if body < data.len() {
                        let at = body + rng.below(data.len() - body);
                        data[at] ^= 1 << rng.below(8);
                    }
                }
            }
            let frames = feed_tolerant(open_nvdec(&cfg).as_mut(), &flipped);
            assert!(frames.len() <= FRAMES);
            for f in &frames {
                assert_eq!((f.width, f.height), (W, H));
            }

            // 4. Whole stream cut mid-NAL as a single packet, plus empty packets.
            let whole: Vec<u8> = clean.packets.iter().flat_map(|(d, _)| d.clone()).collect();
            let cut = whole[..whole.len() * 3 / 5].to_vec();
            let frames = feed_tolerant(
                open_nvdec(&cfg).as_mut(),
                &[(Vec::new(), 0), (cut, 0), (Vec::new(), 1)],
            );
            assert!(frames.len() <= FRAMES);

            // 5. Mismatched codec: HEVC bytes into an H.264 decoder (and vice versa).
            let other = if codec == VideoCodec::H264 {
                annexb_stream("mismatch", "pattern_256x256_4f.h265", VideoCodec::Hevc)
            } else {
                annexb_stream("mismatch", "pattern_256x256_4f.h264", VideoCodec::H264)
            };
            feed_tolerant(open_nvdec(&cfg).as_mut(), &other.packets);
        }

        // Malformed codec configuration records are rejected at open, never panicking.
        for bad in [
            vec![1_u8, 0x64],
            vec![1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 200, 0x67],
        ] {
            let mut cfg =
                VideoStreamConfig::decode(VideoCodec::H264, W, H, DecodeLimits::standard_4k());
            cfg.extradata = bad;
            let err = default_registry()
                .open_video_decoder_with_backend(CodecBackendId::Nvdec, &cfg)
                .err()
                .expect("malformed avcC must be rejected");
            assert!(matches!(err, CodecError::InvalidBitstream(_)), "{err:?}");
        }
    }

    // -------------------------------------------------------------------------------------
    // GAP3-02: live AV1 hardware decode
    // -------------------------------------------------------------------------------------

    #[test]
    fn nvdec_decodes_av1_ivf_and_av1c_mp4_fixtures_via_codec_registry() {
        if !hardware_or_verify_absent("nvdec_decodes_av1_ivf_and_av1c_mp4_fixtures") {
            return;
        }
        let reg = default_registry();
        let cap = reg
            .capability(CodecId::Video(VideoCodec::Av1), CodecDirection::Decode)
            .expect("AV1 decode capability");
        assert_eq!(
            cap.attempts[0].status,
            BackendStatus::Available { hw: true },
            "RTX-class NVDEC must report AV1 available: {:?}",
            cap.attempts[0]
        );
        assert_eq!(cap.selected, Some(CodecBackendId::Nvdec));

        for stream in av1_streams() {
            if !stream.config.extradata.is_empty() {
                assert_av1c(&stream);
            }
            // Hardware-first selection through the registry (no explicit backend pinning).
            let mut dec = reg
                .open_video_decoder(&stream.config)
                .unwrap_or_else(|e| panic!("{}: open_video_decoder: {e}", stream.label));
            assert_eq!(
                dec.backend(),
                CodecBackendId::Nvdec,
                "{}: registry must select NVDEC for AV1 on NVIDIA hardware",
                stream.label
            );
            // `decode_all` also asserts every frame lands in the caller's preallocated planes.
            let frames = decode_all(dec.as_mut(), &stream);
            verify_frames(&stream, &frames);
        }
    }

    #[test]
    fn nvdec_av1_flush_allows_reuse_across_threads_and_containers() {
        if !hardware_or_verify_absent("nvdec_av1_flush_allows_reuse_across_threads_and_containers")
        {
            return;
        }
        let ivf = ivf_stream("pattern_256x256_4f.ivf");
        let mut dec = open_nvdec(&ivf.config);
        let first = decode_all(dec.as_mut(), &ivf);
        verify_frames(&ivf, &first);

        let handle = std::thread::spawn(move || {
            // Same decoder, after flush, on another thread: the IVF again, then the MP4's
            // samples (whose key sample still carries the in-band sequence header).
            let again = decode_all(dec.as_mut(), &ivf);
            verify_frames(&ivf, &again);
            let mp4 = mp4_stream(
                "pattern_256x256_4f_av1.mp4",
                "pattern_256x256_4f_av1.mp4",
                false,
            );
            let frames = decode_all(dec.as_mut(), &mp4);
            verify_frames(&mp4, &frames);
            for (a, b) in again.iter().zip(&frames) {
                assert_eq!(
                    (&a.y, &a.u, &a.v),
                    (&b.y, &b.u, &b.v),
                    "IVF and MP4 carry the same AV1 bitstream and must decode identically"
                );
            }
            assert!(!dec.pull_frame_into(&mut blank_frame()).unwrap());
        });
        handle.join().expect("decode thread");

        // Dropping a decoder mid-stream (pending frames, no flush) is clean.
        let ivf = ivf_stream("pattern_256x256_4f.ivf");
        let mut dec = open_nvdec(&ivf.config);
        for (data, pts) in ivf.packets.iter().take(2) {
            push(dec.as_mut(), data, *pts).expect("push");
        }
        drop(dec);
    }

    #[test]
    fn nvdec_av1_enforces_decode_limits_and_decoder_caps() {
        if !hardware_or_verify_absent("nvdec_av1_enforces_decode_limits_and_decoder_caps") {
            return;
        }
        let reg = default_registry();
        for narrow in [
            DecodeLimits {
                max_width: 128,
                ..DecodeLimits::standard_4k()
            },
            DecodeLimits {
                max_height: 128,
                ..DecodeLimits::standard_4k()
            },
        ] {
            // Declared dimensions beyond DecodeLimits are refused before any NVDEC work.
            let err = reg
                .open_video_decoder_with_backend(
                    CodecBackendId::Nvdec,
                    &VideoStreamConfig::decode(VideoCodec::Av1, W, H, narrow),
                )
                .err()
                .expect("256x256 AV1 exceeds a 128-pixel limit");
            assert!(matches!(err, CodecError::LimitsExceeded(_)), "{err:?}");

            // The in-band sequence header is checked against DecodeLimits by the backend.
            let stream = ivf_stream("limits");
            let mut dec = open_nvdec(&VideoStreamConfig::decode(VideoCodec::Av1, 0, 0, narrow));
            let mut saw_limits = false;
            for (data, pts) in &stream.packets {
                match push(dec.as_mut(), data, *pts) {
                    Err(CodecError::LimitsExceeded(_)) => saw_limits = true,
                    Err(e) => panic!("unexpected AV1 error {e}"),
                    Ok(()) => {}
                }
            }
            match dec.flush() {
                Err(CodecError::LimitsExceeded(_)) => saw_limits = true,
                Err(e) => panic!("unexpected AV1 flush error {e}"),
                Ok(()) => {}
            }
            assert!(saw_limits, "in-band 256x256 AV1 must violate {narrow:?}");
            assert!(
                !dec.pull_frame_into(&mut blank_frame()).unwrap(),
                "no AV1 frame may be produced beyond DecodeLimits"
            );
        }

        // `max_frames` caps the number of produced pictures.
        let stream = ivf_stream("max_frames");
        let two = DecodeLimits {
            max_frames: 2,
            ..DecodeLimits::standard_4k()
        };
        let mut dec = open_nvdec(&VideoStreamConfig::decode(VideoCodec::Av1, 0, 0, two));
        let mut produced = 0;
        let mut saw_limits = false;
        let mut out = blank_frame();
        for (data, pts) in &stream.packets {
            match push(dec.as_mut(), data, *pts) {
                Err(CodecError::LimitsExceeded(_)) => saw_limits = true,
                Err(e) => panic!("unexpected error {e}"),
                Ok(()) => {}
            }
            while dec.pull_frame_into(&mut out).unwrap() {
                produced += 1;
            }
        }
        if let Err(e) = dec.flush() {
            assert!(matches!(e, CodecError::LimitsExceeded(_)), "{e:?}");
            saw_limits = true;
        }
        while dec.pull_frame_into(&mut out).unwrap() {
            produced += 1;
        }
        assert!(saw_limits, "AV1 max_frames=2 must be reported");
        assert_eq!(
            produced, 2,
            "exactly max_frames AV1 pictures may be produced"
        );

        // cuvidGetDecoderCaps AV1 minimum (128x128 on Ada) and maximum are enforced at open.
        let huge = DecodeLimits {
            max_width: 16384,
            max_height: 16384,
            max_pixels: 1 << 30,
            max_bytes: 1 << 33,
            ..DecodeLimits::standard_4k()
        };
        for (w, h) in [(64, 64), (16384, 16384)] {
            let err = reg
                .open_video_decoder_with_backend(
                    CodecBackendId::Nvdec,
                    &VideoStreamConfig::decode(VideoCodec::Av1, w, h, huge),
                )
                .err()
                .unwrap_or_else(|| panic!("AV1 {w}x{h} is outside NVDEC caps"));
            assert!(
                matches!(err, CodecError::UnsupportedProfile(ref m) if m.contains("cuvidGetDecoderCaps")),
                "AV1 {w}x{h}: {err:?}"
            );
        }
    }

    #[test]
    fn nvdec_av1_survives_corrupt_truncated_and_random_obus() {
        if !hardware_or_verify_absent("nvdec_av1_survives_corrupt_truncated_and_random_obus") {
            return;
        }
        let mut rng = Rng(0xA5A5_1F1F_2D2D_3C3C);
        let clean = ivf_stream("corrupt-av1");
        let cfg = clean.config.clone();

        // 1. Pure random packets, half of them opening with a plausible temporal delimiter.
        let mut dec = open_nvdec(&cfg);
        let random: Vec<(Vec<u8>, i64)> = (0..64)
            .map(|i| {
                let len = 1 + rng.below(4096);
                let mut data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
                if len > 4 && i % 2 == 0 {
                    data[..2].copy_from_slice(&[0x12, 0x00]);
                }
                (data, i)
            })
            .collect();
        feed_tolerant(dec.as_mut(), &random);
        // The same decoder recovers on the clean stream after flush.
        let frames = decode_all(dec.as_mut(), &clean);
        verify_frames(&clean, &frames);

        // 2. Truncated temporal units (each cut in half, mid-OBU).
        let truncated: Vec<(Vec<u8>, i64)> = clean
            .packets
            .iter()
            .map(|(d, p)| (d[..d.len() / 2].to_vec(), *p))
            .collect();
        let frames = feed_tolerant(open_nvdec(&cfg).as_mut(), &truncated);
        assert!(frames.len() <= FRAMES);

        // 3. Bit-flipped tile data (OBU headers and frame header bits intact).
        let mut flipped = clean.packets.clone();
        for (data, _) in &mut flipped {
            let frame = obus(data)
                .into_iter()
                .find(|o| o.0 == OBU_FRAME)
                .expect("frame OBU");
            let body = frame.2.start + 8;
            for _ in 0..16 {
                if body < frame.2.end {
                    let at = body + rng.below(frame.2.end - body);
                    data[at] ^= 1 << rng.below(8);
                }
            }
        }
        let frames = feed_tolerant(open_nvdec(&cfg).as_mut(), &flipped);
        assert!(frames.len() <= FRAMES);
        for f in &frames {
            assert_eq!((f.width, f.height), (W, H));
        }

        // 4. OBU size fields that overrun the packet, and forbidden bits set.
        let mut oversized = clean.packets.clone();
        for (data, _) in &mut oversized {
            let frame = obus(data)
                .into_iter()
                .find(|o| o.0 == OBU_FRAME)
                .expect("frame OBU");
            // Rewrite the frame OBU's leb128 size as a maximal 8-byte value.
            let mut patched = data[..frame.1 + 1].to_vec();
            patched.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F]);
            patched.extend_from_slice(&data[frame.2.clone()]);
            *data = patched;
        }
        feed_tolerant(open_nvdec(&cfg).as_mut(), &oversized);
        let mut forbidden = clean.packets.clone();
        for (data, _) in &mut forbidden {
            for (_, header, _) in obus(&data.clone()) {
                data[header] |= 0x80;
            }
        }
        let frames = feed_tolerant(open_nvdec(&cfg).as_mut(), &forbidden);
        assert!(frames.len() <= FRAMES);

        // 5. Sequence header stripped: inter/key frames without any sequence header.
        let headerless: Vec<(Vec<u8>, i64)> = clean
            .packets
            .iter()
            .map(|(d, p)| {
                let kept: Vec<u8> = obus(d)
                    .into_iter()
                    .filter(|o| o.0 != OBU_SEQUENCE_HEADER)
                    .flat_map(|(_, header, payload)| d[header..payload.end].to_vec())
                    .collect();
                (kept, *p)
            })
            .collect();
        let frames = feed_tolerant(open_nvdec(&cfg).as_mut(), &headerless);
        assert!(frames.len() <= FRAMES);

        // 6. Whole stream cut mid-OBU as a single packet, plus empty packets.
        let whole: Vec<u8> = clean.packets.iter().flat_map(|(d, _)| d.clone()).collect();
        let cut = whole[..whole.len() * 3 / 5].to_vec();
        let frames = feed_tolerant(
            open_nvdec(&cfg).as_mut(),
            &[(Vec::new(), 0), (cut, 0), (Vec::new(), 1)],
        );
        assert!(frames.len() <= FRAMES);

        // 7. Mismatched codecs: H.264 Annex B into an AV1 decoder and AV1 into an H.264 one.
        let h264 = annexb_stream("mismatch", "pattern_256x256_4f.h264", VideoCodec::H264);
        feed_tolerant(open_nvdec(&cfg).as_mut(), &h264.packets);
        feed_tolerant(
            open_nvdec(&VideoStreamConfig::decode(
                VideoCodec::H264,
                0,
                0,
                DecodeLimits::standard_4k(),
            ))
            .as_mut(),
            &clean.packets,
        );

        // 8. Malformed av1C configOBUs never panic: rejected at open, or survived at decode.
        for bad in [
            vec![0x81_u8, 0, 0, 0, 0xFF, 0xFF],
            vec![0x81, 0, 0, 0, 0x0A, 0x7F],
            vec![0x81, 0, 0, 0, 0x0A, 0x05, 0, 0],
        ] {
            let mut cfg =
                VideoStreamConfig::decode(VideoCodec::Av1, W, H, DecodeLimits::standard_4k());
            cfg.extradata = bad;
            match default_registry().open_video_decoder_with_backend(CodecBackendId::Nvdec, &cfg) {
                Ok(mut dec) => {
                    let frames = feed_tolerant(dec.as_mut(), &clean.packets);
                    assert!(frames.len() <= FRAMES);
                }
                Err(err) => assert!(matches!(err, CodecError::InvalidBitstream(_)), "{err:?}"),
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod non_linux {
    use mediaio::codec::{
        BackendStatus, CodecBackendId, CodecDirection, CodecId, CodecPolicy, CodecRegistry,
        VideoCodec,
    };

    #[test]
    fn nvdec_is_never_selected_off_linux() {
        let reg = CodecRegistry::probe_with(CodecPolicy::default());
        for cap in reg.capabilities() {
            assert_ne!(
                cap.selected,
                Some(CodecBackendId::Nvdec),
                "{} {}",
                cap.codec,
                cap.direction
            );
            for a in &cap.attempts {
                if a.backend == CodecBackendId::Nvdec {
                    assert_eq!(a.status, BackendStatus::MissingLibrary);
                }
            }
        }
        let cap = reg
            .capability(CodecId::Video(VideoCodec::H264), CodecDirection::Decode)
            .unwrap();
        assert!(
            cap.attempts
                .iter()
                .all(|a| a.backend != CodecBackendId::Nvdec)
        );
    }
}
