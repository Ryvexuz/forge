//! Integration tests for `media_mograph_bridge.rs` (Task IW5-I).

#[path = "../src/media_mograph_bridge.rs"]
mod media_mograph_bridge;

use asset_db::{AssetDb, AssetKind, sha256_hex};
use media_mograph_bridge::{
    MANIFEST_SCHEMA, MAX_DIMENSION, MAX_FPS, MAX_FRAME_COUNT, MAX_SEQUENCE_NAME_LEN,
    MAX_SUBTITLE_TEXT_LEN, MAX_TITLE_TEXT_LEN, MIN_DIMENSION, MIN_FPS, MIN_FRAME_COUNT,
    MographSequenceSpec, render_mograph_sequence,
};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};

fn sample_spec() -> MographSequenceSpec {
    MographSequenceSpec {
        sequence_name: "lower_third_intro".to_string(),
        title_text: "BROADSWORD".to_string(),
        subtitle_text: "MOTION BRIDGE".to_string(),
        width: 320,
        height: 180,
        fps: 24,
        frame_count: 8,
        bg_rgba: [12, 18, 28, 255],
        accent_rgba: [244, 128, 32, 255],
    }
}

#[test]
fn renders_animated_sequence_pngs_and_asset_db_manifest() {
    let spec = sample_spec();
    let mut db = AssetDb::new();
    let out = render_mograph_sequence(&spec, &mut db).expect("sequence render succeeds");

    assert_eq!(out.sequence_name, spec.sequence_name);
    assert_eq!(out.width, spec.width);
    assert_eq!(out.height, spec.height);
    assert_eq!(out.fps, spec.fps);
    assert_eq!(out.frame_count, spec.frame_count);
    assert_eq!(out.frames.len(), spec.frame_count);

    let expected_bytes = (spec.width as usize) * (spec.height as usize) * 4;
    for (i, frame) in out.frames.iter().enumerate() {
        assert_eq!(frame.index, i);
        assert_eq!(frame.width, spec.width);
        assert_eq!(frame.height, spec.height);
        assert_eq!(frame.rgba.len(), expected_bytes);
        let has_opaque = frame.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0);
        let has_rgb = frame
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 0 || p[1] > 0 || p[2] > 0);
        assert!(has_opaque && has_rgb, "frame {i} should be non-blank");
        if i > 0 {
            assert!(
                frame.timestamp_ticks > out.frames[i - 1].timestamp_ticks,
                "timeline timestamps must strictly increase"
            );
        }
    }

    // Animation must genuinely progress across timeline frames.
    let first_hash = out.frames[0].hash;
    let mid_index = spec.frame_count / 2;
    let last_index = spec.frame_count - 1;
    assert_ne!(
        first_hash, out.frames[mid_index].hash,
        "mid frame must differ from frame 0"
    );
    assert_ne!(
        first_hash, out.frames[last_index].hash,
        "final frame must differ from frame 0"
    );
    assert_ne!(
        out.frames[mid_index].hash, out.frames[last_index].hash,
        "final frame must differ from mid frame"
    );

    // Keyframe PNGs: first, mid, last.
    let expected_kfs = [0, mid_index, last_index];
    assert_eq!(out.keyframe_pngs.len(), expected_kfs.len());
    for (kf, &expected_idx) in out.keyframe_pngs.iter().zip(&expected_kfs) {
        assert_eq!(kf.frame_index, expected_idx);
        let expected_uri = format!(
            "media://mograph/{}/frame_{expected_idx}.png",
            spec.sequence_name
        );
        assert_eq!(kf.uri, expected_uri);
        assert_eq!(kf.frame_hash, out.frames[expected_idx].hash);
        assert_eq!(kf.png_sha256, sha256_hex(&kf.png_bytes));

        let decoded = decode_png_raw(&kf.png_bytes, &DecodeLimits::standard_4k())
            .expect("keyframe PNG decodes cleanly");
        assert_eq!(decoded.width, spec.width);
        assert_eq!(decoded.height, spec.height);
        assert_eq!(decoded.bit_depth, 8);
        assert_eq!(decoded.color_type, PngColorType::Rgba);
        assert_eq!(decoded.data, out.frames[expected_idx].rgba);

        let rec = db
            .get_by_uri(&kf.uri)
            .expect("keyframe PNG must exist in AssetDb");
        assert_eq!(rec.id, kf.asset_id);
        assert_eq!(rec.kind, AssetKind::Texture);
        assert_eq!(rec.payload.as_slice(), kf.png_bytes.as_slice());
        assert_eq!(rec.metadata.get("format").map(String::as_str), Some("png"));
    }

    // Manifest entry and dependency graph edges.
    let expected_manifest_uri = format!("media://mograph/{}/manifest.json", spec.sequence_name);
    assert_eq!(out.manifest_uri, expected_manifest_uri);
    let manifest_rec = db
        .get_by_uri(&out.manifest_uri)
        .expect("manifest must exist in AssetDb");
    assert_eq!(manifest_rec.id, out.manifest_asset_id);
    assert_eq!(manifest_rec.kind, AssetKind::Generic);
    assert_eq!(
        manifest_rec.payload.as_slice(),
        out.manifest_json.as_bytes()
    );
    assert!(out.manifest_json.contains(MANIFEST_SCHEMA));
    assert!(
        out.manifest_json
            .contains(&format!("{:016x}", out.sequence_hash))
    );
    assert!(out.manifest_json.contains(&spec.title_text));

    let deps = db.dependencies(out.manifest_asset_id);
    assert_eq!(deps.len(), out.keyframe_pngs.len());
    for kf in &out.keyframe_pngs {
        assert!(deps.contains(&kf.asset_id));
    }
    assert_eq!(db.asset_count(), out.keyframe_pngs.len() + 1);
}

#[test]
fn sequence_rendering_is_deterministic_across_runs() {
    let spec = sample_spec();
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();
    let run_a = render_mograph_sequence(&spec, &mut db_a).expect("first render succeeds");
    let run_b = render_mograph_sequence(&spec, &mut db_b).expect("second render succeeds");

    assert_eq!(run_a.sequence_hash, run_b.sequence_hash);
    assert_eq!(run_a.manifest_json, run_b.manifest_json);
    assert_eq!(run_a.frames.len(), run_b.frames.len());
    for (fa, fb) in run_a.frames.iter().zip(&run_b.frames) {
        assert_eq!(fa.hash, fb.hash);
        assert_eq!(fa.timestamp_ticks, fb.timestamp_ticks);
        assert_eq!(fa.rgba, fb.rgba);
    }
    for (ka, kb) in run_a.keyframe_pngs.iter().zip(&run_b.keyframe_pngs) {
        assert_eq!(ka.png_bytes, kb.png_bytes);
        assert_eq!(ka.png_sha256, kb.png_sha256);
    }
}

#[test]
fn supports_minimal_two_frame_and_non_divisible_fps_specs() {
    let min_spec = MographSequenceSpec {
        sequence_name: "min_card".to_string(),
        title_text: "OK".to_string(),
        subtitle_text: String::new(),
        width: MIN_DIMENSION,
        height: MIN_DIMENSION,
        fps: MAX_FPS,
        frame_count: MIN_FRAME_COUNT,
        bg_rgba: [8, 12, 18, 255],
        accent_rgba: [40, 200, 120, 255],
    };
    let mut db = AssetDb::new();
    let out = render_mograph_sequence(&min_spec, &mut db).expect("minimal spec succeeds");
    assert_eq!(out.keyframe_pngs.len(), 2);
    assert_eq!(out.keyframe_pngs[0].frame_index, 0);
    assert_eq!(out.keyframe_pngs[1].frame_index, 1);
    assert_ne!(out.frames[0].hash, out.frames[1].hash);

    let odd_fps_spec = MographSequenceSpec {
        sequence_name: "fps_29_card".to_string(),
        fps: 29,
        frame_count: 5,
        width: 128,
        height: 72,
        ..min_spec
    };
    let out_odd =
        render_mograph_sequence(&odd_fps_spec, &mut db).expect("non-divisible fps succeeds");
    assert_eq!(out_odd.frames.len(), 5);
    assert_eq!(out_odd.keyframe_pngs.len(), 3);
    assert!(
        db.get_by_uri("media://mograph/fps_29_card/manifest.json")
            .is_some()
    );
}

#[test]
fn rejects_invalid_specs_fail_closed() {
    let base = sample_spec();
    let mut cases: Vec<(&str, MographSequenceSpec)> = vec![
        (
            "zero width",
            MographSequenceSpec {
                width: 0,
                ..base.clone()
            },
        ),
        (
            "zero height",
            MographSequenceSpec {
                height: 0,
                ..base.clone()
            },
        ),
        (
            "width below min",
            MographSequenceSpec {
                width: MIN_DIMENSION - 1,
                ..base.clone()
            },
        ),
        (
            "height above max",
            MographSequenceSpec {
                height: MAX_DIMENSION + 1,
                ..base.clone()
            },
        ),
        (
            "fps zero",
            MographSequenceSpec {
                fps: MIN_FPS - 1,
                ..base.clone()
            },
        ),
        (
            "fps above max",
            MographSequenceSpec {
                fps: MAX_FPS + 1,
                ..base.clone()
            },
        ),
        (
            "frame_count zero",
            MographSequenceSpec {
                frame_count: 0,
                ..base.clone()
            },
        ),
        (
            "frame_count one",
            MographSequenceSpec {
                frame_count: 1,
                ..base.clone()
            },
        ),
        (
            "frame_count above max",
            MographSequenceSpec {
                frame_count: MAX_FRAME_COUNT + 1,
                ..base.clone()
            },
        ),
        (
            "empty sequence name",
            MographSequenceSpec {
                sequence_name: String::new(),
                ..base.clone()
            },
        ),
        (
            "path traversal sequence name",
            MographSequenceSpec {
                sequence_name: "../escape".to_string(),
                ..base.clone()
            },
        ),
        (
            "slash in sequence name",
            MographSequenceSpec {
                sequence_name: "a/b".to_string(),
                ..base.clone()
            },
        ),
        (
            "space in sequence name",
            MographSequenceSpec {
                sequence_name: "bad name".to_string(),
                ..base.clone()
            },
        ),
        (
            "oversized sequence name",
            MographSequenceSpec {
                sequence_name: "a".repeat(MAX_SEQUENCE_NAME_LEN + 1),
                ..base.clone()
            },
        ),
        (
            "empty title",
            MographSequenceSpec {
                title_text: String::new(),
                ..base.clone()
            },
        ),
        (
            "whitespace title",
            MographSequenceSpec {
                title_text: "   \t ".to_string(),
                ..base.clone()
            },
        ),
        (
            "control char in title",
            MographSequenceSpec {
                title_text: "HELLO\nWORLD".to_string(),
                ..base.clone()
            },
        ),
        (
            "oversized title",
            MographSequenceSpec {
                title_text: "T".repeat(MAX_TITLE_TEXT_LEN + 1),
                ..base.clone()
            },
        ),
        (
            "control char in subtitle",
            MographSequenceSpec {
                subtitle_text: "SUB\x00TITLE".to_string(),
                ..base.clone()
            },
        ),
        (
            "oversized subtitle",
            MographSequenceSpec {
                subtitle_text: "S".repeat(MAX_SUBTITLE_TEXT_LEN + 1),
                ..base
            },
        ),
    ];

    let mut db = AssetDb::new();
    for (label, spec) in cases.drain(..) {
        let err = render_mograph_sequence(&spec, &mut db)
            .expect_err(&format!("expected failure for {label}"));
        assert!(!err.is_empty(), "empty error for {label}");
        assert_eq!(db.asset_count(), 0, "AssetDb mutated on rejected {label}");
    }
}
