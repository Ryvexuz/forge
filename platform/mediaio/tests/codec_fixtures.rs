use std::path::{Path, PathBuf};

use foundation::sha256::sha256_hex;
use mediaio::codec::{CodecDirection, CodecError, CodecId, CodecPolicy, CodecRegistry, VideoCodec};
use mediaio::container::{ContainerError, Demuxer, DemuxerOptions, TrackKind, probe_file};
use mediaio::ffmpeg_native::FfmpegNative;
use mediaio::h264::parse_annexb_dimensions;
use mediaio::limits::DecodeLimits;
use mediaio::pattern::read_index;
use mediaio::video::VideoFrame;
use mediaio::yuv::{YuvSpec, yuv420_to_rgba8};

const EXPECTED_WIDTH: u32 = 256;
const EXPECTED_HEIGHT: u32 = 256;
const EXPECTED_FRAMES: usize = 4;
const MAX_FIXTURE_BYTES: usize = 64 * 1024;

const VIDEO_FIXTURES: [&str; 4] = [
    "pattern_256x256_4f.h264",
    "pattern_256x256_4f.h265",
    "pattern_256x256_4f.mp4",
    "pattern_256x256_4f_hevc.mp4",
];

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("codec")
}

// ---------------------------------------------------------------------------
// Annex B NAL helpers
// ---------------------------------------------------------------------------

fn starts_with_annexb_start_code(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 0, 1]) || data.starts_with(&[0, 0, 1])
}

fn split_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0_usize;
    while i + 2 < data.len() {
        if i + 3 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            starts.push((i, i + 4));
            i += 4;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let nal_start = starts[idx].1;
        let nal_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if nal_start < nal_end {
            nals.push(&data[nal_start..nal_end]);
        }
    }
    nals
}

fn assert_h264_annexb_nals(data: &[u8], label: &str) {
    assert!(
        starts_with_annexb_start_code(data),
        "{label}: expected Annex B start code prefix"
    );
    let nals = split_annexb_nals(data);
    assert!(!nals.is_empty(), "{label}: no Annex B NAL units found");

    let mut has_sps = false;
    let mut has_pps = false;
    let mut has_idr = false;
    let mut vcl_slices = 0_usize;

    for (idx, nal) in nals.iter().enumerate() {
        assert!(!nal.is_empty(), "{label}: empty H.264 NAL #{idx}");
        assert_eq!(
            nal[0] & 0x80,
            0,
            "{label}: H.264 NAL #{idx} has non-zero forbidden_zero_bit (header=0x{:02x})",
            nal[0]
        );
        let nal_type = nal[0] & 0x1F;
        match nal_type {
            7 => has_sps = true,
            8 => has_pps = true,
            5 => {
                has_idr = true;
                vcl_slices += 1;
            }
            1..=4 => vcl_slices += 1,
            _ => {}
        }
    }

    assert!(has_sps, "{label}: missing H.264 SPS (NAL type 7)");
    assert!(has_pps, "{label}: missing H.264 PPS (NAL type 8)");
    assert!(has_idr, "{label}: missing H.264 IDR slice (NAL type 5)");
    assert!(
        vcl_slices >= EXPECTED_FRAMES,
        "{label}: expected at least {EXPECTED_FRAMES} H.264 VCL slice NALs, found {vcl_slices}"
    );
}

fn assert_hevc_annexb_nals(data: &[u8], label: &str) {
    assert!(
        starts_with_annexb_start_code(data),
        "{label}: expected Annex B start code prefix"
    );
    let nals = split_annexb_nals(data);
    assert!(!nals.is_empty(), "{label}: no Annex B NAL units found");

    let mut has_vps = false;
    let mut has_sps = false;
    let mut has_pps = false;
    let mut has_idr = false;
    let mut vcl_slices = 0_usize;

    for (idx, nal) in nals.iter().enumerate() {
        assert!(
            nal.len() >= 2,
            "{label}: HEVC NAL #{idx} shorter than 2-byte NAL header ({} bytes)",
            nal.len()
        );
        assert_eq!(
            nal[0] & 0x80,
            0,
            "{label}: HEVC NAL #{idx} has non-zero forbidden_zero_bit (header=0x{:02x})",
            nal[0]
        );
        let nal_type = (nal[0] >> 1) & 0x3F;
        match nal_type {
            32 => has_vps = true,
            33 => has_sps = true,
            34 => has_pps = true,
            19 | 20 => {
                has_idr = true;
                vcl_slices += 1;
            }
            0..=31 => vcl_slices += 1,
            _ => {}
        }
    }

    assert!(has_vps, "{label}: missing HEVC VPS (NAL type 32)");
    assert!(has_sps, "{label}: missing HEVC SPS (NAL type 33)");
    assert!(has_pps, "{label}: missing HEVC PPS (NAL type 34)");
    assert!(has_idr, "{label}: missing HEVC IDR slice (NAL type 19/20)");
    assert!(
        vcl_slices >= EXPECTED_FRAMES,
        "{label}: expected at least {EXPECTED_FRAMES} HEVC VCL slice NALs, found {vcl_slices}"
    );
}

// ---------------------------------------------------------------------------
// PROVENANCE.md strict entry parser
// ---------------------------------------------------------------------------

fn contains_exact_token(haystack: &str, token: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle = token.as_bytes();
    let mut start = 0_usize;
    while let Some(pos) = haystack[start..].find(token) {
        let abs = start + pos;
        let end = abs + needle.len();
        let left_ok = abs == 0
            || !(bytes[abs - 1].is_ascii_alphanumeric()
                || bytes[abs - 1] == b'_'
                || bytes[abs - 1] == b'-'
                || bytes[abs - 1] == b'.');
        let right_ok = end == bytes.len()
            || !(bytes[end].is_ascii_alphanumeric()
                || bytes[end] == b'_'
                || bytes[end] == b'-'
                || bytes[end] == b'.');
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn find_sha256_in_text(text: &str) -> Option<String> {
    for raw in text.split(|c: char| !c.is_ascii_hexdigit()) {
        if raw.len() == 64 {
            return Some(raw.to_ascii_lowercase());
        }
    }
    None
}

fn find_byte_size_in_text(text: &str, expected_size: usize) -> bool {
    let plain = expected_size.to_string();
    if contains_exact_token(text, &plain) {
        return true;
    }
    // Also accept comma-grouped numbers (e.g. "12,345").
    let mut grouped = String::new();
    for (idx, ch) in plain.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let grouped: String = grouped.chars().rev().collect();
    contains_exact_token(text, &grouped)
}

fn extract_provenance_entry(
    provenance: &str,
    filename: &str,
    expected_size: usize,
) -> (String, bool) {
    let lines: Vec<&str> = provenance.lines().collect();

    // First look for a single line containing the exact fixture filename and a 64-hex SHA-256
    // (such as a Markdown table row or bullet item).
    for &line in &lines {
        if contains_exact_token(line, filename)
            && let Some(digest) = find_sha256_in_text(line)
        {
            return (digest, find_byte_size_in_text(line, expected_size));
        }
    }

    // Fall back to a multi-line subsection introduced by the fixture filename.
    for (idx, &line) in lines.iter().enumerate() {
        if !contains_exact_token(line, filename) {
            continue;
        }
        let mut block = String::from(line);
        for &next in &lines[idx + 1..] {
            let trimmed = next.trim();
            if trimmed.starts_with('#')
                || VIDEO_FIXTURES
                    .iter()
                    .any(|&other| other != filename && contains_exact_token(next, other))
            {
                break;
            }
            block.push('\n');
            block.push_str(next);
        }
        if let Some(digest) = find_sha256_in_text(&block) {
            return (digest, find_byte_size_in_text(&block, expected_size));
        }
    }

    panic!("PROVENANCE.md is missing a SHA-256 entry associated with `{filename}`");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn sha256_matches_nist_fips_180_4_vectors() {
    // NIST FIPS 180-4 / CSRC SHA-256 test vectors.
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    // Exact 56-byte boundary where padding spills into a second 64-byte block.
    assert_eq!(
        sha256_hex(&[b'a'; 56]),
        "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
    );
}

#[test]
fn wp_f1_fixtures_and_provenance_exist_are_small_and_match_sha256() {
    let dir = fixture_dir();
    let provenance_path = dir.join("PROVENANCE.md");
    assert!(
        provenance_path.is_file(),
        "missing PROVENANCE.md at {}",
        provenance_path.display()
    );
    let provenance =
        std::fs::read_to_string(&provenance_path).expect("read PROVENANCE.md as UTF-8");
    assert!(
        !provenance.trim().is_empty(),
        "PROVENANCE.md must not be empty"
    );

    // Verify all required provenance metadata sections/fields per CODEC-design.md §2.5 & §5 WP-F1.
    for required in [
        "gen_codec_fixtures",
        "--video",
        "cuvidGetDecoderCaps",
        "nMinWidth",
        "nMinHeight",
        "NvEncGetEncodeCaps",
        "NV_ENC_CAPS_WIDTH_MIN",
        "NV_ENC_CAPS_HEIGHT_MIN",
        "vaQuerySurfaceAttributes",
        "VASurfaceAttribMinWidth",
        "VASurfaceAttribMinHeight",
    ] {
        assert!(
            provenance.contains(required),
            "PROVENANCE.md must record `{required}`"
        );
    }

    let prov_lower = provenance.to_ascii_lowercase();
    assert!(
        prov_lower.contains("va-api") || prov_lower.contains("vaapi"),
        "PROVENANCE.md must record VA-API minimum surface caps"
    );
    assert!(
        prov_lower.contains("driver"),
        "PROVENANCE.md must record host GPU/driver details"
    );
    assert!(
        prov_lower.contains("linux") || prov_lower.contains("host") || prov_lower.contains("os"),
        "PROVENANCE.md must record host OS details"
    );

    for filename in VIDEO_FIXTURES {
        let path = dir.join(filename);
        assert!(
            path.is_file(),
            "missing WP-F1 fixture `{filename}` at {}",
            path.display()
        );
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("failed to read fixture `{filename}`: {e}"));
        assert!(!bytes.is_empty(), "fixture `{filename}` must be non-empty");
        assert!(
            bytes.len() <= MAX_FIXTURE_BYTES,
            "fixture `{filename}` is {} bytes, exceeding small-fixture ceiling of {MAX_FIXTURE_BYTES} bytes",
            bytes.len()
        );

        let actual_sha256 = sha256_hex(&bytes);
        let (recorded_sha256, has_matching_size) =
            extract_provenance_entry(&provenance, filename, bytes.len());
        assert_eq!(
            actual_sha256, recorded_sha256,
            "SHA-256 mismatch for `{filename}` between file on disk and PROVENANCE.md"
        );
        assert!(
            has_matching_size,
            "PROVENANCE.md entry for `{filename}` must record exact byte size {}",
            bytes.len()
        );
    }
}

#[test]
fn wp_f1_h264_annexb_parses_256x256_and_has_sps_pps_idr() {
    let path = fixture_dir().join("pattern_256x256_4f.h264");
    let bytes = std::fs::read(&path).expect("read pattern_256x256_4f.h264");
    assert_eq!(
        parse_annexb_dimensions(&bytes)
            .expect("parse_annexb_dimensions must succeed on H.264 fixture"),
        (EXPECTED_WIDTH, EXPECTED_HEIGHT)
    );
    assert_h264_annexb_nals(&bytes, "pattern_256x256_4f.h264");
}

#[test]
fn wp_f1_h265_annexb_has_valid_framing_and_vps_sps_pps_idr() {
    let path = fixture_dir().join("pattern_256x256_4f.h265");
    let bytes = std::fs::read(&path).expect("read pattern_256x256_4f.h265");
    assert_hevc_annexb_nals(&bytes, "pattern_256x256_4f.h265");
}

fn verify_mp4_demux(filename: &str, expected_codec: VideoCodec) {
    let path = fixture_dir().join(filename);
    let limits = DecodeLimits::standard_4k();

    // 1. Probe container metadata cleanly.
    let info = probe_file(&path, &limits)
        .unwrap_or_else(|e| panic!("probe_file failed on {filename}: {e}"));
    let vtrack = info
        .first_video()
        .unwrap_or_else(|| panic!("{filename}: missing video track"));
    assert_eq!(vtrack.kind, TrackKind::Video);
    assert_eq!(
        vtrack.codec,
        CodecId::Video(expected_codec),
        "{filename}: unexpected video codec"
    );
    assert_eq!(
        (vtrack.width, vtrack.height),
        (Some(EXPECTED_WIDTH), Some(EXPECTED_HEIGHT)),
        "{filename}: unexpected video dimensions"
    );

    // 2. Raw MP4 demuxing (packet count, keyframe presence, monotonic PTS, DecodeLimits).
    let mut raw_demux = Demuxer::open(&path, &limits)
        .unwrap_or_else(|e| panic!("Demuxer::open failed on {filename}: {e}"));
    let stream_idx = raw_demux
        .info()
        .first_video()
        .expect("video track")
        .stream_index;

    let narrow_limits = DecodeLimits {
        max_width: 128,
        ..DecodeLimits::standard_4k()
    };
    assert!(
        matches!(
            raw_demux.video_stream_config(stream_idx, narrow_limits),
            Err(ContainerError::LimitsExceeded(_))
        ),
        "{filename}: video_stream_config must enforce DecodeLimits::max_width"
    );

    let mut raw_packets = 0_usize;
    let mut raw_keyframes = 0_usize;
    let mut prev_raw_pts: Option<i64> = None;
    while let Some(pkt) = raw_demux
        .next_packet()
        .unwrap_or_else(|e| panic!("{filename}: raw next_packet failed: {e}"))
    {
        if pkt.stream_index != stream_idx {
            continue;
        }
        assert!(
            !pkt.data.is_empty(),
            "{filename}: raw packet #{raw_packets} is empty"
        );
        if let Some(prev) = prev_raw_pts {
            assert!(
                pkt.pts > prev,
                "{filename}: non-monotonic raw packet PTS ({} after {prev})",
                pkt.pts
            );
        }
        prev_raw_pts = Some(pkt.pts);
        if pkt.is_keyframe {
            raw_keyframes += 1;
        }
        raw_packets += 1;
    }
    assert_eq!(
        raw_packets, EXPECTED_FRAMES,
        "{filename}: expected {EXPECTED_FRAMES} video packets"
    );
    assert!(
        raw_keyframes >= 1,
        "{filename}: expected at least 1 keyframe packet"
    );

    // 3. Annex B conversion via `DemuxerOptions::annexb()`.
    let mut annexb_demux = Demuxer::open_with_options(&path, &limits, DemuxerOptions::annexb())
        .unwrap_or_else(|e| panic!("Demuxer::open_with_options(annexb) failed on {filename}: {e}"));
    let annexb_stream_idx = annexb_demux
        .info()
        .first_video()
        .expect("video track")
        .stream_index;

    let mut annexb_packets = 0_usize;
    let mut annexb_keyframes = 0_usize;
    let mut prev_annexb_pts: Option<i64> = None;
    let mut combined_annexb = Vec::new();
    while let Some(pkt) = annexb_demux
        .next_packet()
        .unwrap_or_else(|e| panic!("{filename}: Annex B next_packet failed: {e}"))
    {
        if pkt.stream_index != annexb_stream_idx {
            continue;
        }
        assert!(
            !pkt.data.is_empty(),
            "{filename}: Annex B packet #{annexb_packets} is empty"
        );
        assert!(
            starts_with_annexb_start_code(&pkt.data),
            "{filename}: DemuxerOptions::annexb() packet #{annexb_packets} missing Annex B start code"
        );
        if let Some(prev) = prev_annexb_pts {
            assert!(
                pkt.pts > prev,
                "{filename}: non-monotonic Annex B packet PTS ({} after {prev})",
                pkt.pts
            );
        }
        prev_annexb_pts = Some(pkt.pts);
        if pkt.is_keyframe {
            annexb_keyframes += 1;
        }
        combined_annexb.extend_from_slice(&pkt.data);
        annexb_packets += 1;
    }
    assert_eq!(
        annexb_packets, EXPECTED_FRAMES,
        "{filename}: expected {EXPECTED_FRAMES} Annex B packets"
    );
    assert!(
        annexb_keyframes >= 1,
        "{filename}: expected at least 1 Annex B keyframe packet"
    );

    match expected_codec {
        VideoCodec::H264 => {
            assert_eq!(
                parse_annexb_dimensions(&combined_annexb)
                    .expect("H.264 Annex B stream from MP4 must parse dimensions"),
                (EXPECTED_WIDTH, EXPECTED_HEIGHT)
            );
            assert_h264_annexb_nals(&combined_annexb, filename);
        }
        VideoCodec::Hevc => {
            assert_hevc_annexb_nals(&combined_annexb, filename);
        }
        other => panic!("unexpected fixture codec {other}"),
    }
}

#[test]
fn wp_f1_mp4_fixtures_demux_cleanly_with_annexb_conversion() {
    let _ff = FfmpegNative::global().expect("staged LGPL FFmpeg must load");
    verify_mp4_demux("pattern_256x256_4f.mp4", VideoCodec::H264);
    verify_mp4_demux("pattern_256x256_4f_hevc.mp4", VideoCodec::Hevc);
}

fn verify_mp4_decode_and_pattern_indices(
    ff: &FfmpegNative,
    reg: &CodecRegistry,
    filename: &str,
    expected_codec: VideoCodec,
) {
    let path = fixture_dir().join(filename);
    let limits = DecodeLimits::standard_4k();
    let mut demux = Demuxer::open_with_options(&path, &limits, DemuxerOptions::annexb())
        .unwrap_or_else(|e| panic!("open {filename} with Annex B demuxer failed: {e}"));
    let vtrack = demux
        .info()
        .first_video()
        .unwrap_or_else(|| panic!("{filename}: missing video track"))
        .clone();
    assert_eq!(vtrack.codec, CodecId::Video(expected_codec));
    let vcfg = demux
        .video_stream_config(vtrack.stream_index, limits)
        .unwrap_or_else(|e| panic!("{filename}: video_stream_config failed: {e}"));

    let cap = reg
        .capability(CodecId::Video(expected_codec), CodecDirection::Decode)
        .expect("video decode capability entry must exist");

    // Pre-WP-1b, staged FFmpeg provides `h264`/`hevc` via `FfmpegBundledLegacy` (unless a higher-
    // priority HW backend is selected first). Never allow silent skipping when a decoder exists.
    let bundled_legacy_present = ff
        .has_decoder(expected_codec.as_str())
        .expect("FfmpegNative::has_decoder must succeed");
    if bundled_legacy_present {
        assert!(
            cap.selected.is_some(),
            "{filename}: CodecRegistry reported no available {expected_codec} decoder even though staged FFmpeg provides `{}`",
            expected_codec.as_str()
        );
    }

    let Some(expected_backend) = cap.selected else {
        // Post-WP-1b host with no OS/GPU decoder: opening must fail honestly with Unavailable.
        let err = reg
            .open_video_decoder(&vcfg)
            .err()
            .expect("unavailable codec must fail to open");
        assert!(
            matches!(err, CodecError::Unavailable { ref guidance, .. } if !guidance.is_empty()),
            "{filename}: expected CodecError::Unavailable with guidance, got {err:?}"
        );
        eprintln!(
            "DECODER_ABSENT: {filename} ({expected_codec}) has no available decoder on this host; verified CodecError::Unavailable"
        );
        return;
    };

    let mut dec = reg
        .open_video_decoder(&vcfg)
        .unwrap_or_else(|e| panic!("{filename}: open_video_decoder failed despite registry selecting {expected_backend}: {e}"));
    assert_eq!(
        dec.backend(),
        expected_backend,
        "{filename}: opened decoder backend must match registry selection"
    );

    let mut reusable = VideoFrame {
        width: 0,
        height: 0,
        y: Vec::new(),
        u: Vec::new(),
        v: Vec::new(),
        pts: 0,
    };
    let mut decoded = Vec::new();
    while let Some(pkt) = demux
        .next_packet()
        .unwrap_or_else(|e| panic!("{filename}: next_packet failed: {e}"))
    {
        if pkt.stream_index != vtrack.stream_index {
            continue;
        }
        dec.push_packet(&pkt.as_encoded())
            .unwrap_or_else(|e| panic!("{filename}: push_packet failed: {e}"));
        while dec
            .pull_frame_into(&mut reusable)
            .unwrap_or_else(|e| panic!("{filename}: pull_frame_into failed: {e}"))
        {
            decoded.push(reusable.clone());
        }
    }
    dec.flush()
        .unwrap_or_else(|e| panic!("{filename}: decoder flush failed: {e}"));
    while dec
        .pull_frame_into(&mut reusable)
        .unwrap_or_else(|e| panic!("{filename}: drain pull_frame_into failed: {e}"))
    {
        decoded.push(reusable.clone());
    }

    assert_eq!(
        decoded.len(),
        EXPECTED_FRAMES,
        "{filename}: expected {EXPECTED_FRAMES} decoded frames from {expected_backend}, got {}",
        decoded.len()
    );

    let mut prev_decoded_pts: Option<i64> = None;
    for (idx, frame) in decoded.iter().enumerate() {
        assert_eq!(
            (frame.width, frame.height),
            (EXPECTED_WIDTH, EXPECTED_HEIGHT),
            "{filename}: frame {idx} wrong dimensions"
        );
        assert!(
            frame.is_valid_layout(),
            "{filename}: frame {idx} invalid YUV420p plane layout"
        );
        if let Some(prev) = prev_decoded_pts {
            assert!(
                frame.pts > prev,
                "{filename}: frame {idx} non-monotonic decoded PTS ({} after {prev})",
                frame.pts
            );
        }
        prev_decoded_pts = Some(frame.pts);
        let rgba = yuv420_to_rgba8(frame, YuvSpec::BT709_LIMITED)
            .unwrap_or_else(|e| panic!("{filename}: frame {idx} yuv420_to_rgba8 failed: {e}"));
        let observed_index = read_index(&rgba, EXPECTED_WIDTH, EXPECTED_HEIGHT)
            .unwrap_or_else(|e| panic!("{filename}: frame {idx} pattern::read_index failed: {e}"));
        assert_eq!(
            observed_index, idx as u32,
            "{filename}: frame {idx} pattern index mismatch (got {observed_index})"
        );
    }
}

#[test]
fn wp_f1_mp4_fixtures_decode_via_codec_registry_and_match_pattern_indices() {
    let ff = FfmpegNative::global().expect("staged LGPL FFmpeg must load");
    let reg = CodecRegistry::probe_with(CodecPolicy::default());
    verify_mp4_decode_and_pattern_indices(ff, &reg, "pattern_256x256_4f.mp4", VideoCodec::H264);
    verify_mp4_decode_and_pattern_indices(
        ff,
        &reg,
        "pattern_256x256_4f_hevc.mp4",
        VideoCodec::Hevc,
    );
}
