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

// ---------------------------------------------------------------------------
// GAP3-02: royalty-free AV1 fixtures (Ada NVENC → IVF + `av1C` MP4)
// ---------------------------------------------------------------------------

const AV1_FIXTURES: [&str; 2] = ["pattern_256x256_4f.ivf", "pattern_256x256_4f_av1.mp4"];

const OBU_SEQUENCE_HEADER: u8 = 1;
const OBU_TEMPORAL_DELIMITER: u8 = 2;
const OBU_FRAME_HEADER: u8 = 3;
const OBU_FRAME: u8 = 6;

/// One IVF frame: `(pts, temporal_unit)`.
type IvfFrame = (i64, Vec<u8>);

fn read_ivf(name: &str) -> (u16, u16, (u32, u32), Vec<IvfFrame>) {
    let data = std::fs::read(fixture_dir().join(name)).expect("read IVF fixture");
    assert!(
        data.len() >= 32,
        "{name}: shorter than the 32-byte IVF header"
    );
    assert_eq!(&data[0..4], b"DKIF", "{name}: IVF signature");
    assert_eq!(
        u16::from_le_bytes([data[4], data[5]]),
        0,
        "{name}: IVF version"
    );
    assert_eq!(
        u16::from_le_bytes([data[6], data[7]]),
        32,
        "{name}: IVF header size"
    );
    assert_eq!(&data[8..12], b"AV01", "{name}: IVF FourCC");
    let le32 = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let mut frames = Vec::new();
    let mut pos = 32;
    while pos < data.len() {
        assert!(pos + 12 <= data.len(), "{name}: truncated IVF frame header");
        let size = le32(pos) as usize;
        let pts = i64::from_le_bytes(data[pos + 4..pos + 12].try_into().unwrap());
        pos += 12;
        assert!(
            pos + size <= data.len(),
            "{name}: IVF frame overruns the file"
        );
        frames.push((pts, data[pos..pos + size].to_vec()));
        pos += size;
    }
    assert_eq!(
        frames.len(),
        le32(24) as usize,
        "{name}: IVF header frame count"
    );
    (
        u16::from_le_bytes([data[12], data[13]]),
        u16::from_le_bytes([data[14], data[15]]),
        (le32(16), le32(20)),
        frames,
    )
}

/// Splits a low-overhead OBU stream into `(obu_type, whole_obu, payload)`.
fn split_obus<'a>(data: &'a [u8], label: &str) -> Vec<(u8, &'a [u8], &'a [u8])> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let header = data[pos];
        assert_eq!(header & 0x80, 0, "{label}: OBU forbidden bit at byte {pos}");
        assert_eq!(header & 0x01, 0, "{label}: OBU reserved bit at byte {pos}");
        assert_ne!(
            header & 0x02,
            0,
            "{label}: OBU lacks obu_has_size_field at byte {pos}"
        );
        let mut p = pos + 1 + usize::from(header & 0x04 != 0);
        let mut size = 0_usize;
        for i in 0..8 {
            let b = *data
                .get(p)
                .unwrap_or_else(|| panic!("{label}: truncated leb128"));
            p += 1;
            size |= usize::from(b & 0x7F) << (7 * i);
            if b & 0x80 == 0 {
                break;
            }
        }
        assert!(p + size <= data.len(), "{label}: OBU overruns its buffer");
        out.push((
            (header >> 3) & 0x0F,
            &data[pos..p + size],
            &data[p..p + size],
        ));
        pos = p + size;
    }
    out
}

struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl Bits<'_> {
    fn f(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            let byte = self.data[self.bit / 8];
            v = (v << 1) | u32::from((byte >> (7 - self.bit % 8)) & 1);
            self.bit += 1;
        }
        v
    }
}

/// `sequence_header_obu()` (AV1 §5.5.1) → `(seq_profile, reduced_still_picture_header,
/// max_frame_width, max_frame_height)`.
fn parse_sequence_header(payload: &[u8]) -> (u32, u32, u32, u32) {
    let mut r = Bits {
        data: payload,
        bit: 0,
    };
    let seq_profile = r.f(3);
    let _still_picture = r.f(1);
    let reduced = r.f(1);
    if reduced == 1 {
        r.f(5);
    } else {
        assert_eq!(
            r.f(1),
            0,
            "fixture sequence header must not carry timing_info"
        );
        let initial_display_delay_present = r.f(1);
        for _ in 0..=r.f(5) {
            r.f(12);
            if r.f(5) > 7 {
                r.f(1);
            }
            if initial_display_delay_present == 1 && r.f(1) == 1 {
                r.f(4);
            }
        }
    }
    let wb = r.f(4) + 1;
    let hb = r.f(4) + 1;
    let w = r.f(wb) + 1;
    let h = r.f(hb) + 1;
    (seq_profile, reduced, w, h)
}

#[test]
fn gap3_02_av1_fixtures_and_provenance_exist_are_small_and_match_sha256() {
    let dir = fixture_dir();
    let provenance =
        std::fs::read_to_string(dir.join("PROVENANCE.md")).expect("read PROVENANCE.md as UTF-8");
    for required in [
        "## GAP3-02 AV1 Fixtures",
        "gen_codec_fixtures -- --av1",
        "NV_ENC_CODEC_AV1_GUID",
        "NV_ENC_AV1_PROFILE_MAIN_GUID",
        "nvEncGetEncodeGUIDs",
        "nvEncGetEncodeProfileGUIDs",
        "NvEncGetEncodeCaps",
        "cuvidGetDecoderCaps",
        "DynLib::open_path",
        "-c:v copy",
        "royalty-free",
    ] {
        assert!(
            provenance.contains(required),
            "PROVENANCE.md AV1 section must record `{required}`"
        );
    }

    // Live-queried AV1 caps rows for both NVENC and NVDEC must cover the 256x256 fixtures.
    for engine in ["| NVENC (", "| NVDEC ("] {
        let row = provenance
            .lines()
            .find(|l| l.starts_with(engine) && l.contains("| AV1 |"))
            .unwrap_or_else(|| panic!("PROVENANCE.md lacks an AV1 caps row for {engine}"));
        let cells: Vec<&str> = row.split('|').map(str::trim).collect();
        // ["", engine, codec, supported, min_w, min_h, max_w, max_h, ""]
        assert_eq!(cells.len(), 9, "malformed caps row: {row}");
        assert_eq!(cells[3], "yes", "{row}");
        let n: Vec<u32> = cells[4..8]
            .iter()
            .map(|c| {
                c.parse()
                    .unwrap_or_else(|_| panic!("non-numeric cap in {row}"))
            })
            .collect();
        assert!(
            n[0] <= EXPECTED_WIDTH
                && n[1] <= EXPECTED_HEIGHT
                && n[2] >= EXPECTED_WIDTH
                && n[3] >= EXPECTED_HEIGHT,
            "AV1 caps {n:?} must cover {EXPECTED_WIDTH}x{EXPECTED_HEIGHT}: {row}"
        );
    }

    for filename in AV1_FIXTURES {
        let bytes = std::fs::read(dir.join(filename))
            .unwrap_or_else(|e| panic!("missing GAP3-02 fixture `{filename}`: {e}"));
        assert!(!bytes.is_empty(), "fixture `{filename}` must be non-empty");
        assert!(
            bytes.len() <= MAX_FIXTURE_BYTES,
            "fixture `{filename}` is {} bytes, over the {MAX_FIXTURE_BYTES}-byte ceiling",
            bytes.len()
        );
        let (recorded, has_size) = extract_provenance_entry(&provenance, filename, bytes.len());
        assert_eq!(
            sha256_hex(&bytes),
            recorded,
            "SHA-256 mismatch for `{filename}` between file on disk and PROVENANCE.md"
        );
        assert!(
            has_size,
            "PROVENANCE.md entry for `{filename}` must record exact byte size {}",
            bytes.len()
        );
    }
}

#[test]
fn gap3_02_ivf_has_one_key_then_inter_temporal_units_with_main_256x256_sequence_header() {
    let (w, h, timebase, frames) = read_ivf("pattern_256x256_4f.ivf");
    assert_eq!(
        (u32::from(w), u32::from(h)),
        (EXPECTED_WIDTH, EXPECTED_HEIGHT)
    );
    assert_eq!(timebase, (30, 1), "IVF timebase rate/scale");
    assert_eq!(frames.len(), EXPECTED_FRAMES);
    for (idx, (pts, tu)) in frames.iter().enumerate() {
        let label = format!("IVF temporal unit {idx}");
        assert_eq!(*pts, idx as i64, "{label}: PTS");
        let obus = split_obus(tu, &label);
        assert_eq!(
            obus.first().map(|o| o.0),
            Some(OBU_TEMPORAL_DELIMITER),
            "{label}: must open with a temporal delimiter"
        );
        assert!(
            obus[0].2.is_empty(),
            "{label}: temporal delimiter has a payload"
        );
        let seq = obus.iter().find(|o| o.0 == OBU_SEQUENCE_HEADER);
        if idx == 0 {
            let seq = seq.unwrap_or_else(|| panic!("{label}: missing sequence header"));
            assert_eq!(
                parse_sequence_header(seq.2),
                (0, 0, EXPECTED_WIDTH, EXPECTED_HEIGHT),
                "{label}: Main profile 256x256 sequence header"
            );
        }
        let frame_obus: Vec<_> = obus
            .iter()
            .filter(|o| o.0 == OBU_FRAME || o.0 == OBU_FRAME_HEADER)
            .collect();
        assert_eq!(frame_obus.len(), 1, "{label}: exactly one frame per unit");
        let mut r = Bits {
            data: frame_obus[0].2,
            bit: 0,
        };
        assert_eq!(r.f(1), 0, "{label}: show_existing_frame");
        let frame_type = r.f(2);
        assert_eq!(
            frame_type,
            if idx == 0 { 0 } else { 1 },
            "{label}: frame_type (KEY_FRAME first, INTER_FRAME after)"
        );
        assert_eq!(r.f(1), 1, "{label}: show_frame");
    }
}

#[test]
fn gap3_02_av1_containers_demux_cleanly_and_mp4_is_a_pure_stream_copy() {
    let _ff = FfmpegNative::global().expect("staged LGPL FFmpeg must load");
    let (_, _, _, ivf_frames) = read_ivf("pattern_256x256_4f.ivf");
    let ivf_seq_obu = split_obus(&ivf_frames[0].1, "IVF TU 0")
        .into_iter()
        .find(|o| o.0 == OBU_SEQUENCE_HEADER)
        .expect("IVF sequence header")
        .1
        .to_vec();
    let limits = DecodeLimits::standard_4k();

    for filename in AV1_FIXTURES {
        let path = fixture_dir().join(filename);
        let info = probe_file(&path, &limits)
            .unwrap_or_else(|e| panic!("probe_file failed on {filename}: {e}"));
        let vtrack = info
            .first_video()
            .unwrap_or_else(|| panic!("{filename}: missing video track"));
        assert_eq!(vtrack.kind, TrackKind::Video);
        assert_eq!(vtrack.codec, CodecId::Video(VideoCodec::Av1), "{filename}");
        assert_eq!(
            (vtrack.width, vtrack.height),
            (Some(EXPECTED_WIDTH), Some(EXPECTED_HEIGHT)),
            "{filename}: dimensions"
        );

        let mut demux = Demuxer::open(&path, &limits)
            .unwrap_or_else(|e| panic!("Demuxer::open failed on {filename}: {e}"));
        let stream_idx = demux.info().first_video().expect("video").stream_index;
        for narrow in [
            DecodeLimits {
                max_width: 128,
                ..DecodeLimits::standard_4k()
            },
            DecodeLimits {
                max_pixels: 128 * 128,
                ..DecodeLimits::standard_4k()
            },
        ] {
            assert!(
                matches!(
                    demux.video_stream_config(stream_idx, narrow),
                    Err(ContainerError::LimitsExceeded(_))
                ),
                "{filename}: video_stream_config must enforce {narrow:?}"
            );
        }
        let cfg = demux
            .video_stream_config(stream_idx, limits)
            .unwrap_or_else(|e| panic!("{filename}: video_stream_config: {e}"));
        assert_eq!(cfg.codec, VideoCodec::Av1);
        assert_eq!((cfg.width, cfg.height), (EXPECTED_WIDTH, EXPECTED_HEIGHT));
        let is_mp4 = filename.ends_with(".mp4");
        if is_mp4 {
            // ISO/IEC AV1-in-ISOBMFF `av1C`: marker/version byte, Main profile, then the
            // configOBUs, which must be exactly the encoder's in-band sequence header.
            let av1c = &cfg.extradata;
            assert!(av1c.len() > 4, "{filename}: av1C missing");
            assert_eq!(av1c[0], 0x81, "{filename}: av1C marker=1 version=1");
            assert_eq!(av1c[1] >> 5, 0, "{filename}: av1C seq_profile");
            assert_eq!(&av1c[4..], &ivf_seq_obu[..], "{filename}: av1C configOBUs");
        }

        let mut packets = Vec::new();
        while let Some(pkt) = demux
            .next_packet()
            .unwrap_or_else(|e| panic!("{filename}: next_packet failed: {e}"))
        {
            if pkt.stream_index == stream_idx {
                packets.push(pkt);
            }
        }
        assert_eq!(packets.len(), EXPECTED_FRAMES, "{filename}: packet count");
        assert!(
            packets[0].is_keyframe,
            "{filename}: first packet must be a keyframe"
        );
        assert_eq!(
            packets.iter().filter(|p| p.is_keyframe).count(),
            1,
            "{filename}: single-GOP fixture carries exactly one keyframe"
        );
        for pair in packets.windows(2) {
            assert!(
                pair[1].pts > pair[0].pts,
                "{filename}: non-monotonic PTS ({} after {})",
                pair[1].pts,
                pair[0].pts
            );
        }
        for (idx, (pkt, (_, tu))) in packets.iter().zip(&ivf_frames).enumerate() {
            // `-c:v copy` must only drop the temporal delimiter (ISOBMFF forbids it in samples);
            // every other OBU byte is the NVENC output verbatim.
            let expected: Vec<u8> = if is_mp4 {
                split_obus(tu, "IVF")
                    .into_iter()
                    .filter(|o| o.0 != OBU_TEMPORAL_DELIMITER)
                    .flat_map(|o| o.1.to_vec())
                    .collect()
            } else {
                tu.clone()
            };
            assert_eq!(pkt.data, expected, "{filename}: packet {idx} bytes");
        }
    }
}

#[test]
fn gap3_02_av1_fixtures_decode_via_codec_registry_and_match_pattern_indices() {
    let _ff = FfmpegNative::global().expect("staged LGPL FFmpeg must load");
    let reg = CodecRegistry::probe_with(CodecPolicy::default());
    let cap = reg
        .capability(CodecId::Video(VideoCodec::Av1), CodecDirection::Decode)
        .expect("AV1 decode capability entry must exist");
    let limits = DecodeLimits::standard_4k();

    for filename in AV1_FIXTURES {
        let path = fixture_dir().join(filename);
        let mut demux =
            Demuxer::open(&path, &limits).unwrap_or_else(|e| panic!("open {filename}: {e}"));
        let stream_idx = demux.info().first_video().expect("video").stream_index;
        let vcfg = demux
            .video_stream_config(stream_idx, limits)
            .unwrap_or_else(|e| panic!("{filename}: video_stream_config: {e}"));

        let Some(expected_backend) = cap.selected else {
            // No GPU AV1 decoder and no staged software AV1 decoder: fail honestly.
            let err = reg
                .open_video_decoder(&vcfg)
                .err()
                .expect("unavailable AV1 decode must fail to open");
            assert!(
                matches!(err, CodecError::Unavailable { ref guidance, .. } if !guidance.is_empty()),
                "{filename}: expected CodecError::Unavailable with guidance, got {err:?}"
            );
            eprintln!(
                "DECODER_ABSENT: {filename} (AV1) has no available decoder on this host; verified CodecError::Unavailable"
            );
            continue;
        };

        let mut dec = reg
            .open_video_decoder(&vcfg)
            .unwrap_or_else(|e| panic!("{filename}: open_video_decoder ({expected_backend}): {e}"));
        assert_eq!(dec.backend(), expected_backend, "{filename}: backend");

        let mut out = VideoFrame {
            width: 0,
            height: 0,
            y: Vec::new(),
            u: Vec::new(),
            v: Vec::new(),
            pts: 0,
        };
        let mut decoded = Vec::new();
        let mut packet_pts = Vec::new();
        while let Some(pkt) = demux
            .next_packet()
            .unwrap_or_else(|e| panic!("{filename}: next_packet: {e}"))
        {
            if pkt.stream_index != stream_idx {
                continue;
            }
            packet_pts.push(pkt.pts);
            dec.push_packet(&pkt.as_encoded())
                .unwrap_or_else(|e| panic!("{filename}: push_packet: {e}"));
            while dec
                .pull_frame_into(&mut out)
                .unwrap_or_else(|e| panic!("{filename}: pull_frame_into: {e}"))
            {
                decoded.push(out.clone());
            }
        }
        dec.flush()
            .unwrap_or_else(|e| panic!("{filename}: flush: {e}"));
        while dec
            .pull_frame_into(&mut out)
            .unwrap_or_else(|e| panic!("{filename}: drain: {e}"))
        {
            decoded.push(out.clone());
        }

        assert_eq!(
            decoded.len(),
            EXPECTED_FRAMES,
            "{filename}: decoded frame count from {expected_backend}"
        );
        let mut indices = Vec::new();
        for (idx, frame) in decoded.iter().enumerate() {
            assert_eq!(
                (frame.width, frame.height),
                (EXPECTED_WIDTH, EXPECTED_HEIGHT),
                "{filename}: frame {idx} dimensions"
            );
            assert!(frame.is_valid_layout(), "{filename}: frame {idx} layout");
            assert_eq!(frame.pts, packet_pts[idx], "{filename}: frame {idx} PTS");
            let rgba = yuv420_to_rgba8(frame, YuvSpec::BT709_LIMITED)
                .unwrap_or_else(|e| panic!("{filename}: frame {idx} yuv420_to_rgba8: {e}"));
            indices.push(
                read_index(&rgba, EXPECTED_WIDTH, EXPECTED_HEIGHT)
                    .unwrap_or_else(|e| panic!("{filename}: frame {idx} read_index: {e}")),
            );
        }
        assert!(
            packet_pts.windows(2).all(|p| p[1] > p[0]),
            "{filename}: monotonic PTS"
        );
        assert_eq!(indices, [0, 1, 2, 3], "{filename}: pattern indices");
    }
}
