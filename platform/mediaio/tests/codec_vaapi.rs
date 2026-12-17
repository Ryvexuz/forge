//! VA-API H.264 (WP-4) and HEVC (GAP4-01) hardware decode backend tests
//! (CODEC-design.md §2.4, §2.5, §3.3).
//!
//! Hardware presence is decided independently of `VaApiBackend`: an AMD (`0x1002`) or Intel
//! (`0x8086`) DRM render node under `/sys/class/drm/renderD*/device/vendor`, PLUS `libva.so.2`
//! AND a matching VA-API DRI driver (`radeonsi_drv_video.so` / `iHD_drv_video.so` /
//! `i965_drv_video.so`) on disk. When present (as AMD `0x1002:0x1901` at `renderD128` on this
//! dual-GPU host), every probe/decode failure fails the test and every decode explicitly targets
//! `CodecBackendId::VaApi` via `open_video_decoder_with_backend` asserting
//! `decoder.backend() == CodecBackendId::VaApi` (never passing via NVDEC or
//! `FfmpegBundledLegacy`). Only when hardware or driver libraries are genuinely absent do tests
//! emit `HARDWARE_ABSENT` after verifying VA-API reports honestly unavailable.

#[cfg(target_os = "linux")]
mod linux {
    use std::path::{Path, PathBuf};

    use mediaio::codec::{
        BackendStatus, CodecBackendId, CodecDirection, CodecError, CodecId, CodecPolicy,
        CodecRegistry, EncodedPacket, VideoCodec, VideoDecoder, VideoStreamConfig,
    };
    use mediaio::container::{Demuxer, DemuxerOptions};
    use mediaio::limits::DecodeLimits;
    use mediaio::pattern::{generate_yuv420_frame, read_index};
    use mediaio::video::VideoFrame;
    use mediaio::yuv::{YuvSpec, yuv420_to_rgba8};

    const W: u32 = 256;
    const H: u32 = 256;
    const FRAMES: usize = 4;
    const MIN_PSNR_DB: f64 = 30.0;

    const LIBVA_DIRS: [&str; 4] = [
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib64",
        "/usr/lib",
        "/usr/lib/aarch64-linux-gnu",
    ];

    const DRI_SUBDIRS: [&str; 2] = ["dri", "va/drivers"];

    struct IndependentVaHardware {
        render_node: String,
        vendor: String,
        nvidia_render_nodes: Vec<String>,
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("codec")
            .join(name)
    }

    /// Independent raw OS check (never consults `VaApiBackend`).
    fn detect_vaapi_hardware() -> Result<IndependentVaHardware, String> {
        let mut amd_or_intel: Option<(String, String)> = None;
        let mut nvidia_nodes = Vec::new();

        for idx in 128..=135 {
            let name = format!("renderD{idx}");
            let dev_path = format!("/dev/dri/{name}");
            if !Path::new(&dev_path).exists() {
                continue;
            }
            let vendor_path = format!("/sys/class/drm/{name}/device/vendor");
            let Ok(vendor) = std::fs::read_to_string(&vendor_path) else {
                continue;
            };
            let vendor = vendor.trim().to_ascii_lowercase();
            if vendor == "0x10de" {
                nvidia_nodes.push(dev_path);
            } else if (vendor == "0x1002" || vendor == "0x8086") && amd_or_intel.is_none() {
                amd_or_intel = Some((dev_path, vendor));
            }
        }

        let Some((render_node, vendor)) = amd_or_intel else {
            return Err("no AMD (0x1002) or Intel (0x8086) DRM renderD128..135 node found".into());
        };

        let libva_found = LIBVA_DIRS
            .iter()
            .any(|d| Path::new(d).join("libva.so.2").exists());
        if !libva_found {
            return Err("libva.so.2 not found in system library directories".into());
        }

        let expected_drivers: &[&str] = if vendor == "0x1002" {
            &["radeonsi_drv_video.so"]
        } else {
            &["iHD_drv_video.so", "i965_drv_video.so"]
        };
        let mut dri_found = false;
        if let Ok(env_dir) = std::env::var("LIBVA_DRIVERS_PATH") {
            for dir in env_dir.split(':') {
                if expected_drivers
                    .iter()
                    .any(|drv| Path::new(dir).join(drv).exists())
                {
                    dri_found = true;
                    break;
                }
            }
        }
        if !dri_found {
            for base in LIBVA_DIRS {
                for sub in DRI_SUBDIRS {
                    let dir = Path::new(base).join(sub);
                    if expected_drivers.iter().any(|drv| dir.join(drv).exists()) {
                        dri_found = true;
                        break;
                    }
                }
            }
        }
        if !dri_found {
            return Err(format!(
                "no matching VA-API DRI driver ({expected_drivers:?}) found for vendor {vendor}"
            ));
        }

        Ok(IndependentVaHardware {
            render_node,
            vendor,
            nvidia_render_nodes: nvidia_nodes,
        })
    }

    fn default_registry() -> CodecRegistry {
        CodecRegistry::probe_with(CodecPolicy::default())
    }

    fn hardware_or_verify_absent(test: &str) -> Option<IndependentVaHardware> {
        match detect_vaapi_hardware() {
            Ok(hw) => Some(hw),
            Err(reason) => {
                let reg = default_registry();
                let cap = reg
                    .capability(CodecId::Video(VideoCodec::H264), CodecDirection::Decode)
                    .expect("H.264 decode capability");
                let va = cap
                    .attempts
                    .iter()
                    .find(|a| a.backend == CodecBackendId::VaApi)
                    .expect("VA-API must be attempted for H.264 decode");
                assert!(
                    !matches!(va.status, BackendStatus::Available { .. }),
                    "VA-API claims availability without AMD/Intel VA hardware: {va:?}"
                );
                let err = reg
                    .open_video_decoder_with_backend(
                        CodecBackendId::VaApi,
                        &VideoStreamConfig::decode(
                            VideoCodec::H264,
                            W,
                            H,
                            DecodeLimits::standard_4k(),
                        ),
                    )
                    .err()
                    .expect("VA-API must not open without hardware");
                assert!(matches!(err, CodecError::Unavailable { .. }), "{err:?}");
                eprintln!("HARDWARE_ABSENT: {test}: {reason}; verified VA-API reports unavailable");
                None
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
    // Bitstream & stream helpers
    // -------------------------------------------------------------------------------------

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

    fn split_h264_access_units(data: &[u8]) -> Vec<Vec<u8>> {
        let starts = nal_starts(data);
        let mut aus: Vec<Vec<u8>> = Vec::new();
        let mut current: Vec<u8> = Vec::new();
        let mut current_has_vcl = false;
        for (idx, &(sc, payload)) in starts.iter().enumerate() {
            let end = starts.get(idx + 1).map_or(data.len(), |&(next, _)| next);
            let nal = &data[payload..end];
            let t = nal[0] & 0x1F;
            let is_vcl = (1..=5).contains(&t);
            let first_slice = is_vcl && nal.len() > 1 && nal[1] & 0x80 != 0;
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

    fn split_hevc_access_units(data: &[u8]) -> Vec<Vec<u8>> {
        let starts = nal_starts(data);
        let mut aus: Vec<Vec<u8>> = Vec::new();
        let mut current: Vec<u8> = Vec::new();
        let mut current_has_vcl = false;
        for (idx, &(sc, payload)) in starts.iter().enumerate() {
            let end = starts.get(idx + 1).map_or(data.len(), |&(next, _)| next);
            let nal = &data[payload..end];
            let t = (nal[0] >> 1) & 0x3F;
            let is_vcl = t <= 31;
            let first_slice = is_vcl && nal.len() > 2 && nal[2] & 0x80 != 0;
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

    fn mp4_h264_stream(label: &'static str, annexb: bool) -> Stream {
        mp4_stream(label, "pattern_256x256_4f.mp4", annexb)
    }

    fn mp4_hevc_stream(label: &'static str, annexb: bool) -> Stream {
        mp4_stream(label, "pattern_256x256_4f_hevc.mp4", annexb)
    }

    fn annexb_h264_stream(label: &'static str) -> Stream {
        let data = std::fs::read(fixture("pattern_256x256_4f.h264")).expect("read H.264 fixture");
        let aus = split_h264_access_units(&data);
        assert_eq!(aus.len(), FRAMES, "{label}: access unit split");
        // Unknown dimensions (0x0): VA-API learns geometry from the in-band SPS.
        let config = VideoStreamConfig::decode(VideoCodec::H264, 0, 0, DecodeLimits::standard_4k());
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

    fn annexb_hevc_stream(label: &'static str) -> Stream {
        let data = std::fs::read(fixture("pattern_256x256_4f.h265")).expect("read H.265 fixture");
        let aus = split_hevc_access_units(&data);
        assert_eq!(aus.len(), FRAMES, "{label}: access unit split");
        // Unknown dimensions (0x0): VA-API learns geometry from the in-band SPS.
        let config = VideoStreamConfig::decode(VideoCodec::Hevc, 0, 0, DecodeLimits::standard_4k());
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

    fn push(dec: &mut dyn VideoDecoder, data: &[u8], pts: i64) -> Result<(), CodecError> {
        dec.push_packet(&EncodedPacket {
            data,
            pts,
            dts: None,
            duration: None,
            is_keyframe: false,
        })
    }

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
                    "{label}: pull_frame_into must reuse caller's preallocated planes"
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

    fn open_vaapi(config: &VideoStreamConfig) -> Box<dyn VideoDecoder> {
        let dec = default_registry()
            .open_video_decoder_with_backend(CodecBackendId::VaApi, config)
            .unwrap_or_else(|e| panic!("VA-API open failed on AMD/Intel hardware: {e}"));
        assert_eq!(
            dec.backend(),
            CodecBackendId::VaApi,
            "must explicitly run on CodecBackendId::VaApi"
        );
        dec
    }

    // -------------------------------------------------------------------------------------
    // Tests
    // -------------------------------------------------------------------------------------

    #[test]
    fn vaapi_probe_matches_independent_hardware_and_skips_nvidia_nodes() {
        let Some(hw) =
            hardware_or_verify_absent("vaapi_probe_matches_independent_hardware_and_skips_nvidia")
        else {
            return;
        };
        let reg = default_registry();

        // H.264 decode must be Available { hw: true } on AMD/Intel VA-API hardware.
        let h264_cap = reg
            .capability(CodecId::Video(VideoCodec::H264), CodecDirection::Decode)
            .expect("H.264 decode capability");
        let va_h264 = h264_cap
            .attempts
            .iter()
            .find(|a| a.backend == CodecBackendId::VaApi)
            .expect("VA-API attempt must be recorded for H.264 decode");
        assert_eq!(
            va_h264.status,
            BackendStatus::Available { hw: true },
            "VA-API H.264 probe must succeed on {} (vendor {}): {va_h264:?}",
            hw.render_node,
            hw.vendor
        );
        let version = va_h264.version.as_deref().expect("VA-API version string");
        assert!(
            version.starts_with("vaapi "),
            "unexpected VA-API version string: {version}"
        );
        assert!(
            va_h264.detail.contains(&hw.render_node),
            "expected VA-API to pick {} (got detail: {})",
            hw.render_node,
            va_h264.detail
        );
        // Note: on hosts without `nvidia-vaapi-driver`, NVIDIA render nodes fail `vaInitialize`
        // and are skipped. If `nvidia-vaapi-driver` were installed and an NVIDIA node preceded
        // AMD/Intel in `renderD128..=135`, VA-API probe could select that NVIDIA node instead.
        for nv_node in &hw.nvidia_render_nodes {
            assert!(
                !va_h264.detail.contains(nv_node),
                "VA-API must skip NVIDIA node {nv_node}, got detail: {}",
                va_h264.detail
            );
        }

        // HEVC decode must also be Available { hw: true } on AMD/Intel VA-API hardware.
        let hevc_cap = reg
            .capability(CodecId::Video(VideoCodec::Hevc), CodecDirection::Decode)
            .expect("HEVC decode capability");
        let va_hevc = hevc_cap
            .attempts
            .iter()
            .find(|a| a.backend == CodecBackendId::VaApi)
            .expect("VA-API attempt must be recorded for HEVC decode");
        assert_eq!(
            va_hevc.status,
            BackendStatus::Available { hw: true },
            "VA-API HEVC probe must succeed on {} (vendor {}): {va_hevc:?}",
            hw.render_node,
            hw.vendor
        );
        let hevc_version = va_hevc
            .version
            .as_deref()
            .expect("VA-API HEVC version string");
        assert!(
            hevc_version.starts_with("vaapi "),
            "unexpected VA-API HEVC version string: {hevc_version}"
        );
        assert!(
            va_hevc.detail.contains(&hw.render_node),
            "expected VA-API HEVC to pick {} (got detail: {})",
            hw.render_node,
            va_hevc.detail
        );
        for nv_node in &hw.nvidia_render_nodes {
            assert!(
                !va_hevc.detail.contains(nv_node),
                "VA-API HEVC must skip NVIDIA node {nv_node}, got detail: {}",
                va_hevc.detail
            );
        }

        // AV1 and VP9 remain UnsupportedProfile in VA-API (CODEC-design.md §2.4, §3.3).
        for codec in [VideoCodec::Av1, VideoCodec::Vp9] {
            let cap = reg
                .capability(CodecId::Video(codec), CodecDirection::Decode)
                .expect("decode capability");
            let va = cap
                .attempts
                .iter()
                .find(|a| a.backend == CodecBackendId::VaApi)
                .unwrap_or_else(|| panic!("VA-API must be attempted for {codec} decode"));
            assert_eq!(
                va.status,
                BackendStatus::UnsupportedProfile,
                "{codec}: VA-API must report UnsupportedProfile, got {va:?}"
            );
            assert_ne!(cap.selected, Some(CodecBackendId::VaApi), "{codec}");
            let err = reg
                .open_video_decoder_with_backend(
                    CodecBackendId::VaApi,
                    &VideoStreamConfig::decode(codec, W, H, DecodeLimits::standard_4k()),
                )
                .err()
                .unwrap_or_else(|| panic!("VA-API must reject {codec}"));
            assert!(
                matches!(err, CodecError::Unavailable { .. }),
                "{codec}: expected Unavailable, got {err:?}"
            );
        }

        // VA-API is decode-only and never attempted for encode, audio, or SW-only codecs.
        for cap in reg.capabilities() {
            let vaapi_eligible = cap.direction == CodecDirection::Decode
                && matches!(
                    cap.codec,
                    CodecId::Video(
                        VideoCodec::H264 | VideoCodec::Hevc | VideoCodec::Vp9 | VideoCodec::Av1
                    )
                );
            if !vaapi_eligible {
                assert!(
                    cap.attempts
                        .iter()
                        .all(|a| a.backend != CodecBackendId::VaApi),
                    "{} {}: VA-API must not be attempted",
                    cap.codec,
                    cap.direction
                );
            }
        }

        // `force_software_ffmpeg` skips VA-API for VP9/AV1.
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
                    .all(|a| a.backend != CodecBackendId::VaApi)
            );
        }
    }

    #[test]
    fn vaapi_decodes_wp_f1_h264_mp4_and_annexb_fixtures() {
        if hardware_or_verify_absent("vaapi_decodes_wp_f1_h264_mp4_and_annexb_fixtures").is_none() {
            return;
        }

        // 1. WP-F1 MP4 converted to Annex B (`DemuxerOptions::annexb()`)
        let mp4_annexb = mp4_h264_stream("pattern_256x256_4f.mp4 (annexb)", true);
        let mut dec = open_vaapi(&mp4_annexb.config);
        let frames = decode_all(dec.as_mut(), &mp4_annexb);
        verify_frames(&mp4_annexb, &frames);

        // 2. WP-F1 MP4 with raw length-prefixed packets + `avcC` extradata
        let mp4_avcc = mp4_h264_stream("pattern_256x256_4f.mp4 (avcC)", false);
        assert_eq!(
            mp4_avcc.config.extradata.first(),
            Some(&1),
            "raw MP4 demux must expose avcC extradata"
        );
        let mut dec = open_vaapi(&mp4_avcc.config);
        let frames = decode_all(dec.as_mut(), &mp4_avcc);
        verify_frames(&mp4_avcc, &frames);

        // 3. WP-F1 raw `.h264` Annex B elementary stream (0x0 declared dimensions)
        let raw_h264 = annexb_h264_stream("pattern_256x256_4f.h264");
        let mut dec = open_vaapi(&raw_h264.config);
        let frames = decode_all(dec.as_mut(), &raw_h264);
        verify_frames(&raw_h264, &frames);
    }

    #[test]
    fn vaapi_flush_allows_reuse_and_decoder_is_send() {
        if hardware_or_verify_absent("vaapi_flush_allows_reuse_and_decoder_is_send").is_none() {
            return;
        }
        let stream = mp4_h264_stream("pattern_256x256_4f.mp4 (reuse)", true);
        let mut dec = open_vaapi(&stream.config);
        let first = decode_all(dec.as_mut(), &stream);
        verify_frames(&stream, &first);

        // Move the flushed decoder to another thread and decode the stream a second time.
        let handle = std::thread::spawn(move || {
            let second = decode_all(dec.as_mut(), &stream);
            verify_frames(&stream, &second);
            assert!(!dec.pull_frame_into(&mut blank_frame()).unwrap());
        });
        handle.join().expect("VA-API decode thread");

        // Dropping mid-stream (without flush) cleans up VA resources cleanly.
        let stream2 = annexb_h264_stream("pattern_256x256_4f.h264 (drop)");
        let mut dec = open_vaapi(&stream2.config);
        for (data, pts) in stream2.packets.iter().take(2) {
            push(dec.as_mut(), data, *pts).expect("push");
        }
        drop(dec);
    }

    #[test]
    fn vaapi_enforces_decode_limits_and_surface_caps() {
        if hardware_or_verify_absent("vaapi_enforces_decode_limits_and_surface_caps").is_none() {
            return;
        }
        let reg = default_registry();
        let narrow = DecodeLimits {
            max_width: 128,
            ..DecodeLimits::standard_4k()
        };

        // 1. Declared dimensions beyond DecodeLimits are rejected at open.
        let err = reg
            .open_video_decoder_with_backend(
                CodecBackendId::VaApi,
                &VideoStreamConfig::decode(VideoCodec::H264, W, H, narrow),
            )
            .err()
            .expect("256x256 exceeds max_width=128");
        assert!(matches!(err, CodecError::LimitsExceeded(_)), "{err:?}");

        // 2. In-band SPS dimensions beyond DecodeLimits are rejected before surface allocation.
        let stream = annexb_h264_stream("limits-inband");
        let mut dec = open_vaapi(&VideoStreamConfig::decode(VideoCodec::H264, 0, 0, narrow));
        let mut saw_limits = false;
        for (data, pts) in &stream.packets {
            if matches!(
                push(dec.as_mut(), data, *pts),
                Err(CodecError::LimitsExceeded(_))
            ) {
                saw_limits = true;
                break;
            }
        }
        assert!(saw_limits, "in-band 256x256 SPS must violate max_width=128");
        assert!(!dec.pull_frame_into(&mut blank_frame()).unwrap());

        // 3. `max_frames = 2` caps produced frames.
        let two = DecodeLimits {
            max_frames: 2,
            ..DecodeLimits::standard_4k()
        };
        let mut dec = open_vaapi(&VideoStreamConfig::decode(VideoCodec::H264, 0, 0, two));
        let mut produced = 0_usize;
        let mut saw_frame_limit = false;
        let mut out = blank_frame();
        for (data, pts) in &stream.packets {
            match push(dec.as_mut(), data, *pts) {
                Err(CodecError::LimitsExceeded(_)) => saw_frame_limit = true,
                Err(e) => panic!("unexpected error: {e}"),
                Ok(()) => {}
            }
            while dec.pull_frame_into(&mut out).unwrap() {
                produced += 1;
            }
        }
        if let Err(e) = dec.flush() {
            assert!(matches!(e, CodecError::LimitsExceeded(_)), "{e:?}");
            saw_frame_limit = true;
        }
        while dec.pull_frame_into(&mut out).unwrap() {
            produced += 1;
        }
        assert!(saw_frame_limit, "max_frames=2 must trigger LimitsExceeded");
        assert_eq!(produced, 2, "must emit at most max_frames=2 frames");

        // 4. `vaQuerySurfaceAttributes` min/max dimensions enforced at open.
        let huge = DecodeLimits {
            max_width: 16384,
            max_height: 16384,
            max_pixels: 1 << 30,
            max_bytes: 1 << 33,
            ..DecodeLimits::standard_4k()
        };
        for (w, h) in [(32_u32, 32_u32), (16384_u32, 16384_u32)] {
            let err = reg
                .open_video_decoder_with_backend(
                    CodecBackendId::VaApi,
                    &VideoStreamConfig::decode(VideoCodec::H264, w, h, huge),
                )
                .err()
                .unwrap_or_else(|| panic!("H.264 {w}x{h} should be outside VA-API surface caps"));
            assert!(
                matches!(err, CodecError::UnsupportedProfile(ref m) if m.contains("vaQuerySurfaceAttributes")),
                "H.264 {w}x{h}: unexpected error {err:?}"
            );
        }
    }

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
                "corrupt input produced invalid VideoFrame layout"
            );
            assert!(f.width <= 4096 && f.height <= 4096);
        }
        frames
    }

    #[test]
    fn vaapi_survives_corrupt_truncated_and_fuzz_bitstreams() {
        if hardware_or_verify_absent("vaapi_survives_corrupt_truncated_and_fuzz_bitstreams")
            .is_none()
        {
            return;
        }
        let mut rng = Rng(0xA5A5_5A5A_F00D_CAFE);
        let clean = annexb_h264_stream("corrupt-clean");
        let cfg = VideoStreamConfig::decode(VideoCodec::H264, 0, 0, DecodeLimits::standard_4k());

        // 1. Random packets with injected Annex B start codes + clean recovery after flush.
        let mut dec = open_vaapi(&cfg);
        let random: Vec<(Vec<u8>, i64)> = (0..64)
            .map(|i| {
                let len = 1 + rng.below(2048);
                let mut data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
                if len > 8 && i % 2 == 0 {
                    let at = rng.below(len - 4);
                    data[at..at + 4].copy_from_slice(&[0, 0, 0, 1]);
                }
                (data, i)
            })
            .collect();
        feed_tolerant(dec.as_mut(), &random);
        let recovered = decode_all(dec.as_mut(), &clean);
        verify_frames(&clean, &recovered);

        // 2. Truncated access units (cut in half).
        let truncated: Vec<(Vec<u8>, i64)> = clean
            .packets
            .iter()
            .map(|(d, p)| (d[..d.len() / 2].to_vec(), *p))
            .collect();
        let frames = feed_tolerant(open_vaapi(&cfg).as_mut(), &truncated);
        assert!(frames.len() <= FRAMES);

        // 3. Bit-flipped slice payloads (keeping headers intact).
        let mut flipped = clean.packets.clone();
        for (data, _) in &mut flipped {
            let last_start = nal_starts(data).last().map_or(0, |&(_, p)| p);
            let body = last_start + 8;
            for _ in 0..16 {
                if body < data.len() {
                    let at = body + rng.below(data.len() - body);
                    data[at] ^= 1 << rng.below(8);
                }
            }
        }
        let frames = feed_tolerant(open_vaapi(&cfg).as_mut(), &flipped);
        assert!(frames.len() <= FRAMES);

        // 4. Whole stream cut mid-NAL in a single packet + empty packets.
        let whole: Vec<u8> = clean.packets.iter().flat_map(|(d, _)| d.clone()).collect();
        let cut = whole[..whole.len() * 3 / 5].to_vec();
        let frames = feed_tolerant(
            open_vaapi(&cfg).as_mut(),
            &[(Vec::new(), 0), (cut, 0), (Vec::new(), 1)],
        );
        assert!(frames.len() <= FRAMES);

        // 5. Mismatched codec: HEVC `.h265` bytes fed to H.264 VA-API decoder.
        let hevc_bytes =
            std::fs::read(fixture("pattern_256x256_4f.h265")).expect("read H.265 fixture");
        feed_tolerant(open_vaapi(&cfg).as_mut(), &[(hevc_bytes, 0)]);

        // 6. Malformed `avcC` extradata records rejected cleanly at open.
        for bad in [
            vec![1_u8, 0x64],
            vec![1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 200, 0x67],
            vec![2, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 1, 0x67],
        ] {
            let mut bad_cfg =
                VideoStreamConfig::decode(VideoCodec::H264, W, H, DecodeLimits::standard_4k());
            bad_cfg.extradata = bad;
            let err = default_registry()
                .open_video_decoder_with_backend(CodecBackendId::VaApi, &bad_cfg)
                .err()
                .expect("malformed avcC must fail at open");
            assert!(matches!(err, CodecError::InvalidBitstream(_)), "{err:?}");
        }
    }

    /// Minimal MSB-first H.264 RBSP writer for synthetic Annex B Main-profile I_PCM bitstreams.
    struct AnnexBWriter {
        bytes: Vec<u8>,
        cur: u8,
        used: u8,
    }

    impl AnnexBWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur: 0,
                used: 0,
            }
        }

        fn push_bit(&mut self, bit: u8) {
            self.cur = (self.cur << 1) | (bit & 1);
            self.used += 1;
            if self.used == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.used = 0;
            }
        }

        fn push_bits(&mut self, val: u32, count: u8) {
            for shift in (0..count).rev() {
                self.push_bit(((val >> shift) & 1) as u8);
            }
        }

        fn push_ue(&mut self, val: u32) {
            let code_num = u64::from(val) + 1;
            let bits = (64 - code_num.leading_zeros()) as u8;
            for _ in 0..(bits - 1) {
                self.push_bit(0);
            }
            for shift in (0..bits).rev() {
                self.push_bit(((code_num >> shift) & 1) as u8);
            }
        }

        fn push_se(&mut self, val: i32) {
            let code_num = if val <= 0 {
                (-2_i64 * i64::from(val)) as u32
            } else {
                (2_i64 * i64::from(val) - 1) as u32
            };
            self.push_ue(code_num);
        }

        fn align_zero(&mut self) {
            while self.used != 0 {
                self.push_bit(0);
            }
        }

        fn push_aligned_bytes(&mut self, data: &[u8]) {
            debug_assert_eq!(self.used, 0);
            self.bytes.extend_from_slice(data);
        }

        fn into_nal(mut self, nal_header: u8) -> Vec<u8> {
            // `rbsp_trailing_bits()`: stop bit `1` then zero-pad to byte boundary.
            self.push_bit(1);
            self.align_zero();
            // Insert H.264 emulation-prevention bytes (0x00 0x00 0x00..=0x03 -> 0x00 0x00 0x03 ..).
            let mut nal = Vec::with_capacity(self.bytes.len() + 8);
            nal.push(nal_header);
            let mut zeros = 0_u8;
            for b in self.bytes {
                if zeros == 2 && b <= 3 {
                    nal.push(3);
                    zeros = 0;
                }
                nal.push(b);
                if b == 0 {
                    zeros = zeros.saturating_add(1);
                } else {
                    zeros = 0;
                }
            }
            nal
        }
    }

    /// Main-profile SPS (`profile_idc=77`, `constraint_set_flags=0`, `max_num_ref_frames=2`,
    /// `vui_parameters_present_flag=0`) always reusing `sps_id = 0` so `reorder_depth() == 2`.
    fn build_main_sps_nal(
        coded_w: u32,
        coded_h: u32,
        crop_right: u32,
        crop_bottom: u32,
    ) -> Vec<u8> {
        assert_eq!(coded_w % 16, 0);
        assert_eq!(coded_h % 16, 0);
        let mut w = AnnexBWriter::new();
        w.push_bits(77, 8); // profile_idc = Main
        w.push_bits(0x00, 8); // constraint_set_flags = 0 (reorder_depth uses max_num_ref_frames)
        w.push_bits(31, 8); // level_idc = 3.1
        w.push_ue(0); // seq_parameter_set_id = 0 (reused across resolution changes)
        w.push_ue(0); // log2_max_frame_num_minus4 = 0 (4-bit frame_num)
        w.push_ue(0); // pic_order_cnt_type = 0
        w.push_ue(0); // log2_max_pic_order_cnt_lsb_minus4 = 0 (4-bit pic_order_cnt_lsb)
        w.push_ue(2); // max_num_ref_frames = 2 => reorder_depth = 2
        w.push_bit(0); // gaps_in_frame_num_value_allowed_flag
        w.push_ue(coded_w / 16 - 1);
        w.push_ue(coded_h / 16 - 1);
        w.push_bit(1); // frame_mbs_only_flag = 1
        w.push_bit(1); // direct_8x8_inference_flag = 1
        if crop_right > 0 || crop_bottom > 0 {
            w.push_bit(1); // frame_cropping_flag = 1
            w.push_ue(0); // frame_crop_left_offset
            w.push_ue(crop_right);
            w.push_ue(0); // frame_crop_top_offset
            w.push_ue(crop_bottom);
        } else {
            w.push_bit(0); // frame_cropping_flag = 0
        }
        w.push_bit(0); // vui_parameters_present_flag = 0
        w.into_nal(0x67)
    }

    /// CAVLC PPS referencing `pps_id = 0` and `sps_id = 0`, with deblocking control enabled.
    fn build_main_pps_nal() -> Vec<u8> {
        let mut w = AnnexBWriter::new();
        w.push_ue(0); // pic_parameter_set_id = 0
        w.push_ue(0); // seq_parameter_set_id = 0
        w.push_bit(0); // entropy_coding_mode_flag = 0 (CAVLC)
        w.push_bit(0); // bottom_field_pic_order_in_frame_present_flag
        w.push_ue(0); // num_slice_groups_minus1
        w.push_ue(0); // num_ref_idx_l0_default_active_minus1
        w.push_ue(0); // num_ref_idx_l1_default_active_minus1
        w.push_bit(0); // weighted_pred_flag
        w.push_bits(0, 2); // weighted_bipred_idc
        w.push_se(0); // pic_init_qp_minus26
        w.push_se(0); // pic_init_qs_minus26
        w.push_se(0); // chroma_qp_index_offset
        w.push_bit(1); // deblocking_filter_control_present_flag = 1
        w.push_bit(0); // constrained_intra_pred_flag
        w.push_bit(0); // redundant_pic_cnt_present_flag
        w.into_nal(0x68)
    }

    /// Lossless I_PCM CAVLC I-slice whose macroblock `(mx, my)` carries `(y, u, v)` returned by `color`.
    fn build_ipcm_slice_nal(
        coded_w: u32,
        coded_h: u32,
        is_idr: bool,
        frame_num: u32,
        poc_lsb: u32,
        color: impl Fn(u32, u32) -> (u8, u8, u8),
    ) -> Vec<u8> {
        let mb_w = coded_w / 16;
        let mb_h = coded_h / 16;
        let mut w = AnnexBWriter::new();
        w.push_ue(0); // first_mb_in_slice
        w.push_ue(2); // slice_type = I (2)
        w.push_ue(0); // pic_parameter_set_id = 0
        w.push_bits(frame_num, 4);
        if is_idr {
            w.push_ue(0); // idr_pic_id
        }
        w.push_bits(poc_lsb, 4);
        if is_idr {
            w.push_bit(0); // no_output_of_prior_pics_flag
            w.push_bit(0); // long_term_reference_flag
        } else {
            w.push_bit(0); // adaptive_ref_pic_marking_mode_flag
        }
        w.push_se(0); // slice_qp_delta
        w.push_ue(1); // disable_deblocking_filter_idc = 1 (preserve exact I_PCM samples)

        for my in 0..mb_h {
            for mx in 0..mb_w {
                let (y, u, v) = color(mx, my);
                w.push_ue(25); // mb_type = I_PCM (25) in I-slice
                w.align_zero(); // pcm_alignment_zero_bit
                w.push_aligned_bytes(&[y; 256]);
                w.push_aligned_bytes(&[u; 64]);
                w.push_aligned_bytes(&[v; 64]);
            }
        }
        w.into_nal(if is_idr { 0x65 } else { 0x41 })
    }

    fn annexb_au(nals: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for nal in nals {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        out
    }

    fn mb_pattern(base_y: u8, u: u8, v: u8) -> impl Fn(u32, u32) -> (u8, u8, u8) {
        move |mx, my| {
            // Spatially distinct luma per macroblock (kept in [24, 224]) so any mis-crop or
            // stride error immediately mismatches at the bottom-right corner.
            let y = base_y.wrapping_add(((mx * 7 + my * 13) & 0x3F) as u8);
            (y, u, v)
        }
    }

    fn assert_ipcm_frame(
        frame: &VideoFrame,
        expected_size: (u32, u32),
        expected_pts: i64,
        expected_yuv: (u8, u8, u8),
        label: &str,
    ) {
        let (expected_w, expected_h) = expected_size;
        let (base_y, expected_u, expected_v) = expected_yuv;
        assert_eq!(
            (frame.width, frame.height),
            (expected_w, expected_h),
            "{label}: decoded frame dimensions"
        );
        assert_eq!(frame.pts, expected_pts, "{label}: PTS");
        assert!(frame.is_valid_layout(), "{label}: plane layout");
        let pat = mb_pattern(base_y, expected_u, expected_v);
        // Check top-left, center, and bottom-right pixels (including outside smaller resolutions).
        let probes = [
            (0_u32, 0_u32),
            (expected_w / 2, expected_h / 2),
            (expected_w - 1, expected_h - 1),
        ];
        for (px, py) in probes {
            let (exp_y, exp_u, exp_v) = pat(px / 16, py / 16);
            let got_y = frame.y[(py * expected_w + px) as usize];
            let cw = expected_w / 2;
            let got_u = frame.u[((py / 2) * cw + (px / 2)) as usize];
            let got_v = frame.v[((py / 2) * cw + (px / 2)) as usize];
            assert_eq!(
                (got_y, got_u, got_v),
                (exp_y, exp_u, exp_v),
                "{label}: pixel ({px},{py}) mismatch"
            );
        }
    }

    #[test]
    fn vaapi_midstream_resolution_change_reusing_sps_id_drains_old_size() {
        if hardware_or_verify_absent(
            "vaapi_midstream_resolution_change_reusing_sps_id_drains_old_size",
        )
        .is_none()
        {
            return;
        }

        let cfg = VideoStreamConfig::decode(VideoCodec::H264, 0, 0, DecodeLimits::standard_4k());
        let mut dec = open_vaapi(&cfg);
        let mut out = blank_frame();
        let pps = build_main_pps_nal();

        let drain_ready = |dec: &mut dyn VideoDecoder, out: &mut VideoFrame| -> Vec<VideoFrame> {
            let mut frames = Vec::new();
            while dec
                .pull_frame_into(out)
                .expect("pull_frame_into must succeed")
            {
                frames.push(out.clone());
            }
            frames
        };

        // Stage 1 (initial): 128x96 using sps_id=0 (reorder_depth=2 -> both frames stay pending).
        let sps_small = build_main_sps_nal(128, 96, 0, 0);
        let au0 = annexb_au(&[
            &sps_small,
            &pps,
            &build_ipcm_slice_nal(128, 96, true, 0, 0, mb_pattern(40, 100, 200)),
        ]);
        let au1 = annexb_au(&[&build_ipcm_slice_nal(
            128,
            96,
            false,
            1,
            2,
            mb_pattern(72, 104, 196),
        )]);
        push(dec.as_mut(), &au0, 1000).expect("push 128x96 frame 0");
        push(dec.as_mut(), &au1, 2000).expect("push 128x96 frame 1");
        assert!(
            drain_ready(dec.as_mut(), &mut out).is_empty(),
            "both 128x96 frames must still be pending in DPB before resolution switch"
        );

        // Stage 2 (GROW): 256x192 reusing sps_id=0. Pushing the new SPS overwrites sps_table[0]
        // before session recreate; draining the old 128x96 frames must use the old session SPS
        // (not the new 256x192 SPS, which would fail vaGetImage / bounds checks).
        let sps_big = build_main_sps_nal(256, 192, 0, 0);
        let au2 = annexb_au(&[
            &sps_big,
            &pps,
            &build_ipcm_slice_nal(256, 192, true, 0, 0, mb_pattern(100, 140, 90)),
        ]);
        let au3 = annexb_au(&[&build_ipcm_slice_nal(
            256,
            192,
            false,
            1,
            2,
            mb_pattern(132, 144, 86),
        )]);
        push(dec.as_mut(), &au2, 3000)
            .expect("mid-stream GROW 128x96 -> 256x192 reusing sps_id=0 must succeed");
        let drained_small = drain_ready(dec.as_mut(), &mut out);
        assert_eq!(
            drained_small.len(),
            2,
            "GROW session recreate must drain both pending 128x96 frames"
        );
        assert_ipcm_frame(
            &drained_small[0],
            (128, 96),
            1000,
            (40, 100, 200),
            "grow drain #0",
        );
        assert_ipcm_frame(
            &drained_small[1],
            (128, 96),
            2000,
            (72, 104, 196),
            "grow drain #1",
        );

        push(dec.as_mut(), &au3, 4000).expect("push 256x192 frame 3");
        assert!(
            drain_ready(dec.as_mut(), &mut out).is_empty(),
            "both 256x192 frames must still be pending in DPB before shrink switch"
        );

        // Stage 3 (SHRINK with crop): 156x108 (coded 160x112, crop_right=2, crop_bottom=2) reusing
        // sps_id=0. Draining the pending 256x192 frames must preserve full 256x192 geometry and
        // bottom-right pixels (not silently mis-crop to 156x108).
        let sps_shrunk = build_main_sps_nal(160, 112, 2, 2);
        let au4 = annexb_au(&[
            &sps_shrunk,
            &pps,
            &build_ipcm_slice_nal(160, 112, true, 0, 0, mb_pattern(60, 180, 120)),
        ]);
        let au5 = annexb_au(&[&build_ipcm_slice_nal(
            160,
            112,
            false,
            1,
            2,
            mb_pattern(92, 184, 116),
        )]);
        push(dec.as_mut(), &au4, 5000)
            .expect("mid-stream SHRINK 256x192 -> 156x108 reusing sps_id=0 must succeed");
        let drained_big = drain_ready(dec.as_mut(), &mut out);
        assert_eq!(
            drained_big.len(),
            2,
            "SHRINK session recreate must drain both pending 256x192 frames"
        );
        assert_ipcm_frame(
            &drained_big[0],
            (256, 192),
            3000,
            (100, 140, 90),
            "shrink drain #0",
        );
        assert_ipcm_frame(
            &drained_big[1],
            (256, 192),
            4000,
            (132, 144, 86),
            "shrink drain #1",
        );

        push(dec.as_mut(), &au5, 6000).expect("push 156x108 frame 5");
        assert!(
            drain_ready(dec.as_mut(), &mut out).is_empty(),
            "both 156x108 frames must still be pending in DPB before flush"
        );

        // Also push a trailing SPS-only packet reusing sps_id=0 with a different size right before
        // `flush()` to prove `flush()` also reads back using the session SPS rather than `sps_table`.
        let sps_trailing = build_main_sps_nal(320, 240, 0, 0);
        push(dec.as_mut(), &annexb_au(&[&sps_trailing]), 7000)
            .expect("trailing SPS-only packet must succeed");
        dec.flush()
            .expect("flush must drain pending 156x108 frames using session SPS");
        let drained_shrunk = drain_ready(dec.as_mut(), &mut out);
        assert_eq!(
            drained_shrunk.len(),
            2,
            "flush must drain both pending 156x108 frames"
        );
        assert_ipcm_frame(
            &drained_shrunk[0],
            (156, 108),
            5000,
            (60, 180, 120),
            "flush drain #0",
        );
        assert_ipcm_frame(
            &drained_shrunk[1],
            (156, 108),
            6000,
            (92, 184, 116),
            "flush drain #1",
        );
        assert!(!dec.pull_frame_into(&mut out).unwrap());
    }

    // -------------------------------------------------------------------------------------
    // GAP4-01: VA-API HEVC Main 8-bit 4:2:0 hardware decode tests
    // -------------------------------------------------------------------------------------

    fn build_hevc_sps_nal(
        width: u32,
        height: u32,
        chroma_idc: u32,
        bit_depth_minus8: u32,
    ) -> Vec<u8> {
        let mut w = AnnexBWriter::new();
        w.push_bits(0, 4); // vps_id
        w.push_bits(0, 3); // max_sub_layers_minus1
        w.push_bit(1); // temporal_id_nesting_flag
        w.push_bits(0, 2); // general_profile_space
        w.push_bit(0); // general_tier_flag
        w.push_bits(if bit_depth_minus8 > 0 { 2 } else { 1 }, 5);
        w.push_bits(0, 32); // compatibility flags
        w.push_bits(0, 24); // constraint hi
        w.push_bits(0, 24); // constraint lo
        w.push_bits(93, 8); // level 3.1
        w.push_ue(0); // sps_id
        w.push_ue(chroma_idc);
        if chroma_idc == 3 {
            w.push_bit(0);
        }
        w.push_ue(width);
        w.push_ue(height);
        w.push_bit(0); // conformance_window_flag
        w.push_ue(bit_depth_minus8);
        w.push_ue(bit_depth_minus8);
        w.push_ue(4); // log2_max_pic_order_cnt_lsb_minus4
        w.push_bit(0); // sub_layer_ordering_info_present_flag
        w.push_ue(2); // max_dec_pic_buffering_minus1
        w.push_ue(0); // max_num_reorder_pics
        w.push_ue(0); // max_latency_increase_plus1
        w.push_ue(0); // log2_min_luma_coding_block_size_minus3
        w.push_ue(3); // log2_diff_max_min_luma_coding_block_size
        w.push_ue(0); // log2_min_luma_transform_block_size_minus2
        w.push_ue(3); // log2_diff_max_min_luma_transform_block_size
        w.push_ue(0); // max_transform_hierarchy_depth_inter
        w.push_ue(0); // max_transform_hierarchy_depth_intra
        w.push_bit(0); // scaling_list_enabled_flag
        w.push_bit(0); // amp_enabled_flag
        w.push_bit(1); // sao_enabled_flag
        w.push_bit(0); // pcm_enabled_flag
        w.push_ue(0); // num_short_term_ref_pic_sets
        w.push_bit(0); // long_term_ref_pics_present_flag
        w.push_bit(1); // sps_temporal_mvp_enabled_flag
        w.push_bit(1); // strong_intra_smoothing_enabled_flag
        w.push_bit(0); // vui_parameters_present_flag
        w.push_bit(0); // sps_extension_present_flag
        // Build 2-byte HEVC NAL header (type 33 = SPS, layer 0, tid+1 = 1) + EPB-escaped RBSP.
        w.push_bit(1);
        w.align_zero();
        let mut nal = Vec::with_capacity(w.bytes.len() + 8);
        nal.push(33 << 1);
        nal.push(0x01);
        let mut zeros = 0_u8;
        for b in w.bytes {
            if zeros == 2 && b <= 3 {
                nal.push(3);
                zeros = 0;
            }
            nal.push(b);
            zeros = if b == 0 { zeros.saturating_add(1) } else { 0 };
        }
        nal
    }

    #[test]
    fn vaapi_decodes_wp_f1_hevc_mp4_and_annexb_fixtures() {
        if hardware_or_verify_absent("vaapi_decodes_wp_f1_hevc_mp4_and_annexb_fixtures").is_none() {
            return;
        }

        // 1. WP-F1 HEVC MP4 converted to Annex B (`DemuxerOptions::annexb()`).
        let mp4_annexb = mp4_hevc_stream("pattern_256x256_4f_hevc.mp4 (annexb)", true);
        let mut dec = open_vaapi(&mp4_annexb.config);
        let frames = decode_all(dec.as_mut(), &mp4_annexb);
        verify_frames(&mp4_annexb, &frames);

        // 2. WP-F1 HEVC MP4 with raw length-prefixed packets + `hvcC` extradata.
        let mp4_hvcc = mp4_hevc_stream("pattern_256x256_4f_hevc.mp4 (hvcC)", false);
        assert_eq!(
            mp4_hvcc.config.extradata.first(),
            Some(&1),
            "raw HEVC MP4 demux must expose hvcC extradata"
        );
        assert!(
            mp4_hvcc.config.extradata.len() >= 23,
            "hvcC extradata must be at least 23 bytes"
        );
        let mut dec = open_vaapi(&mp4_hvcc.config);
        let frames = decode_all(dec.as_mut(), &mp4_hvcc);
        verify_frames(&mp4_hvcc, &frames);

        // 3. WP-F1 raw `.h265` Annex B elementary stream (0x0 declared dimensions).
        let raw_h265 = annexb_hevc_stream("pattern_256x256_4f.h265");
        let mut dec = open_vaapi(&raw_h265.config);
        let frames = decode_all(dec.as_mut(), &raw_h265);
        verify_frames(&raw_h265, &frames);
    }

    #[test]
    fn vaapi_hevc_flush_reuse_send_and_limits_and_caps() {
        if hardware_or_verify_absent("vaapi_hevc_flush_reuse_send_and_limits_and_caps").is_none() {
            return;
        }

        // Flush + reuse across threads (`Send`) + mid-stream Drop.
        let stream = mp4_hevc_stream("pattern_256x256_4f_hevc.mp4 (reuse)", true);
        let mut dec = open_vaapi(&stream.config);
        let first = decode_all(dec.as_mut(), &stream);
        verify_frames(&stream, &first);

        let handle = std::thread::spawn(move || {
            let second = decode_all(dec.as_mut(), &stream);
            verify_frames(&stream, &second);
            assert!(!dec.pull_frame_into(&mut blank_frame()).unwrap());
        });
        handle.join().expect("VA-API HEVC decode thread");

        let stream2 = annexb_hevc_stream("pattern_256x256_4f.h265 (drop)");
        let mut dec = open_vaapi(&stream2.config);
        for (data, pts) in stream2.packets.iter().take(2) {
            push(dec.as_mut(), data, *pts).expect("push HEVC");
        }
        drop(dec);

        let reg = default_registry();
        let narrow = DecodeLimits {
            max_width: 128,
            ..DecodeLimits::standard_4k()
        };

        // 1. Declared HEVC dimensions beyond DecodeLimits are rejected at open.
        let err = reg
            .open_video_decoder_with_backend(
                CodecBackendId::VaApi,
                &VideoStreamConfig::decode(VideoCodec::Hevc, W, H, narrow),
            )
            .err()
            .expect("HEVC 256x256 exceeds max_width=128");
        assert!(matches!(err, CodecError::LimitsExceeded(_)), "{err:?}");

        // 2. In-band HEVC SPS dimensions beyond DecodeLimits are rejected before GPU allocation.
        let raw = annexb_hevc_stream("hevc-limits-inband");
        let mut dec = open_vaapi(&VideoStreamConfig::decode(VideoCodec::Hevc, 0, 0, narrow));
        let mut saw_limits = false;
        for (data, pts) in &raw.packets {
            if matches!(
                push(dec.as_mut(), data, *pts),
                Err(CodecError::LimitsExceeded(_))
            ) {
                saw_limits = true;
                break;
            }
        }
        assert!(
            saw_limits,
            "in-band 256x256 HEVC SPS must violate max_width=128"
        );
        assert!(!dec.pull_frame_into(&mut blank_frame()).unwrap());

        // 3. `max_frames = 2` caps produced HEVC frames.
        let two = DecodeLimits {
            max_frames: 2,
            ..DecodeLimits::standard_4k()
        };
        let mut dec = open_vaapi(&VideoStreamConfig::decode(VideoCodec::Hevc, 0, 0, two));
        let mut produced = 0_usize;
        let mut saw_frame_limit = false;
        let mut out = blank_frame();
        for (data, pts) in &raw.packets {
            match push(dec.as_mut(), data, *pts) {
                Err(CodecError::LimitsExceeded(_)) => saw_frame_limit = true,
                Err(e) => panic!("unexpected HEVC error: {e}"),
                Ok(()) => {}
            }
            while dec.pull_frame_into(&mut out).unwrap() {
                produced += 1;
            }
        }
        if let Err(e) = dec.flush() {
            assert!(matches!(e, CodecError::LimitsExceeded(_)), "{e:?}");
            saw_frame_limit = true;
        }
        while dec.pull_frame_into(&mut out).unwrap() {
            produced += 1;
        }
        assert!(
            saw_frame_limit,
            "HEVC max_frames=2 must trigger LimitsExceeded"
        );
        assert_eq!(produced, 2, "HEVC must emit at most max_frames=2 frames");

        // 4. `vaQuerySurfaceAttributes` HEVC min/max dimensions enforced at open.
        let huge = DecodeLimits {
            max_width: 16384,
            max_height: 16384,
            max_pixels: 1 << 30,
            max_bytes: 1 << 33,
            ..DecodeLimits::standard_4k()
        };
        for (w, h) in [(32_u32, 32_u32), (16384_u32, 16384_u32)] {
            let err = reg
                .open_video_decoder_with_backend(
                    CodecBackendId::VaApi,
                    &VideoStreamConfig::decode(VideoCodec::Hevc, w, h, huge),
                )
                .err()
                .unwrap_or_else(|| panic!("HEVC {w}x{h} should be outside VA-API surface caps"));
            assert!(
                matches!(err, CodecError::UnsupportedProfile(ref m) if m.contains("vaQuerySurfaceAttributes")),
                "HEVC {w}x{h}: unexpected error {err:?}"
            );
        }
    }

    #[test]
    fn vaapi_hevc_survives_corrupt_truncated_oversized_and_fuzz_bitstreams() {
        if hardware_or_verify_absent(
            "vaapi_hevc_survives_corrupt_truncated_oversized_and_fuzz_bitstreams",
        )
        .is_none()
        {
            return;
        }

        let mut rng = Rng(0x2650_CAFE_BABE_1337);
        let clean = annexb_hevc_stream("hevc-corrupt-clean");
        let cfg = VideoStreamConfig::decode(VideoCodec::Hevc, 0, 0, DecodeLimits::standard_4k());

        // 1. Random packets with injected Annex B start codes + clean recovery after flush.
        let mut dec = open_vaapi(&cfg);
        let random: Vec<(Vec<u8>, i64)> = (0..64)
            .map(|i| {
                let len = 1 + rng.below(2048);
                let mut data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
                if len > 8 && i % 2 == 0 {
                    let at = rng.below(len - 4);
                    data[at..at + 4].copy_from_slice(&[0, 0, 0, 1]);
                }
                (data, i)
            })
            .collect();
        feed_tolerant(dec.as_mut(), &random);
        let recovered = decode_all(dec.as_mut(), &clean);
        verify_frames(&clean, &recovered);

        // 2. Truncated access units (cut in half).
        let truncated: Vec<(Vec<u8>, i64)> = clean
            .packets
            .iter()
            .map(|(d, p)| (d[..d.len() / 2].to_vec(), *p))
            .collect();
        let frames = feed_tolerant(open_vaapi(&cfg).as_mut(), &truncated);
        assert!(frames.len() <= FRAMES);

        // 3. Bit-flipped slice payloads (keeping headers intact).
        let mut flipped = clean.packets.clone();
        for (data, _) in &mut flipped {
            let last_start = nal_starts(data).last().map_or(0, |&(_, p)| p);
            let body = last_start + 12;
            for _ in 0..16 {
                if body < data.len() {
                    let at = body + rng.below(data.len() - body);
                    data[at] ^= 1 << rng.below(8);
                }
            }
        }
        let frames = feed_tolerant(open_vaapi(&cfg).as_mut(), &flipped);
        assert!(frames.len() <= FRAMES);

        // 4. Whole stream cut mid-NAL in a single packet + empty packets.
        let whole: Vec<u8> = clean.packets.iter().flat_map(|(d, _)| d.clone()).collect();
        let cut = whole[..whole.len() * 3 / 5].to_vec();
        let frames = feed_tolerant(
            open_vaapi(&cfg).as_mut(),
            &[(Vec::new(), 0), (cut, 0), (Vec::new(), 1)],
        );
        assert!(frames.len() <= FRAMES);

        // 5. Mismatched codec: H.264 `.h264` bytes fed to HEVC VA-API decoder.
        let h264_bytes =
            std::fs::read(fixture("pattern_256x256_4f.h264")).expect("read H.264 fixture");
        feed_tolerant(open_vaapi(&cfg).as_mut(), &[(h264_bytes, 0)]);

        // 6. Malformed `hvcC` extradata records rejected cleanly at open.
        for bad in [vec![1_u8, 0x01, 0x60], vec![2_u8; 23], {
            let mut v = vec![0_u8; 23];
            v[0] = 1;
            v[21] = 0xFF;
            v[22] = 1;
            v.extend_from_slice(&[0xA0, 0, 1, 0x01, 0x00, 0x40, 0x01]);
            v
        }] {
            let mut bad_cfg =
                VideoStreamConfig::decode(VideoCodec::Hevc, W, H, DecodeLimits::standard_4k());
            bad_cfg.extradata = bad;
            let err = default_registry()
                .open_video_decoder_with_backend(CodecBackendId::VaApi, &bad_cfg)
                .err()
                .expect("malformed hvcC must fail at open");
            assert!(matches!(err, CodecError::InvalidBitstream(_)), "{err:?}");
        }

        // 7. Unsupported 10-bit and 4:4:4 HEVC SPS rejected cleanly with UnsupportedProfile.
        for (chroma_idc, bd_minus8) in [(1_u32, 2_u32), (3_u32, 0_u32)] {
            let sps = build_hevc_sps_nal(256, 256, chroma_idc, bd_minus8);
            let mut dec = open_vaapi(&cfg);
            let err = push(dec.as_mut(), &annexb_au(&[&sps]), 0)
                .expect_err("10-bit or 4:4:4 HEVC SPS must fail");
            assert!(
                matches!(err, CodecError::UnsupportedProfile(_)),
                "chroma={chroma_idc} bd_m8={bd_minus8}: expected UnsupportedProfile, got {err:?}"
            );
        }

        // 8. Oversized HEVC SPS rejected cleanly with LimitsExceeded (0 panics).
        let oversized_sps = build_hevc_sps_nal(16384, 16384, 1, 0);
        let mut dec = open_vaapi(&cfg);
        let err = push(dec.as_mut(), &annexb_au(&[&oversized_sps]), 0)
            .expect_err("16384x16384 HEVC SPS must violate standard_4k limits");
        assert!(matches!(err, CodecError::LimitsExceeded(_)), "{err:?}");
    }
}

#[cfg(not(target_os = "linux"))]
mod non_linux {
    use mediaio::codec::{
        BackendStatus, CodecBackendId, CodecDirection, CodecId, CodecPolicy, CodecRegistry,
        VideoCodec,
    };

    #[test]
    fn vaapi_is_never_selected_off_linux() {
        let reg = CodecRegistry::probe_with(CodecPolicy::default());
        for cap in reg.capabilities() {
            assert_ne!(
                cap.selected,
                Some(CodecBackendId::VaApi),
                "{} {}",
                cap.codec,
                cap.direction
            );
            for a in &cap.attempts {
                if a.backend == CodecBackendId::VaApi {
                    if matches!(
                        cap.codec,
                        CodecId::Video(VideoCodec::H264 | VideoCodec::Hevc)
                    ) && cap.direction == CodecDirection::Decode
                    {
                        assert_eq!(a.status, BackendStatus::MissingLibrary);
                    } else {
                        assert_eq!(a.status, BackendStatus::UnsupportedProfile);
                    }
                }
            }
        }
    }
}
