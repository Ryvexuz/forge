//! Motion Graphics + Compositor + Timeline render bridge.
//!
//! Drives parametric lower-third / title-card overlay animations from a real
//! `timeline` keyframe clip (`AnimationDriver`), rasterizes each frame's vector
//! overlay via `motion_graphics`, composites it over a background plate through
//! a `compositor` `CompGraph` (straight-alpha Porter-Duff Source-Over with
//! sub-pixel translation in linear light), validates non-blank animated frames,
//! and publishes keyframe PNGs plus a canonical JSON manifest to `asset_db::AssetDb`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use color::linear::{linear_to_srgb_u8, srgb_to_linear_f32};
use compositor::{CompGraph, CompOp, ImageRgba};
use foundation::hash::fnv1a64;
use mediaio::export_rgba_png_bytes;
use motion_graphics::{
    KeyframeTrack, LayerContent, MotionComp, MotionLayer, Transform2D, TransformTrack, TrimMode,
    TrimPath,
};
use timeline::anim::AnimationDriver;
use timeline::driver::TrackDriver;
use timeline::time::{Rate, TICKS_PER_SECOND, Time};
use timeline::track::{Channel, Clip, Interp, Keyframe, Timeline, Track};
use vector2d::path::Path as VectorPath;
use vector2d::stroke::{LineCap, LineJoin, StrokeStyle};

/// Minimum allowed render width or height in pixels.
pub const MIN_DIMENSION: u32 = 32;
/// Maximum allowed render width or height in pixels.
pub const MAX_DIMENSION: u32 = 1920;
/// Minimum allowed sequence frame rate.
pub const MIN_FPS: u32 = 1;
/// Maximum allowed sequence frame rate.
pub const MAX_FPS: u32 = 120;
/// Minimum allowed frame count (at least two frames are required to animate).
pub const MIN_FRAME_COUNT: usize = 2;
/// Maximum allowed frame count.
pub const MAX_FRAME_COUNT: usize = 120;
/// Maximum allowed byte length for `sequence_name`.
pub const MAX_SEQUENCE_NAME_LEN: usize = 64;
/// Maximum allowed byte length for `title_text`.
pub const MAX_TITLE_TEXT_LEN: usize = 128;
/// Maximum allowed byte length for `subtitle_text`.
pub const MAX_SUBTITLE_TEXT_LEN: usize = 160;
/// Canonical manifest schema identifier.
pub const MANIFEST_SCHEMA: &str = "forge.mograph.sequence.v1";

const MAX_COMP_LAYERS: usize = 16;
const MAX_COMP_EXPR_OPS: usize = 128;
const MAX_GRAPH_NODES: usize = 8;

/// Input specification for rendering a parametric animated title-card / lower-third sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MographSequenceSpec {
    pub sequence_name: String,
    pub title_text: String,
    pub subtitle_text: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frame_count: usize,
    pub bg_rgba: [u8; 4],
    pub accent_rgba: [u8; 4],
}

impl MographSequenceSpec {
    /// Fail-closed validation of dimensions, frame rate, frame count, and text/name safety.
    pub fn validate(&self) -> Result<(), String> {
        if self.sequence_name.is_empty() || self.sequence_name.len() > MAX_SEQUENCE_NAME_LEN {
            return Err(format!(
                "sequence_name length must be in 1..={MAX_SEQUENCE_NAME_LEN}"
            ));
        }
        if !self
            .sequence_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(
                "sequence_name must contain only ASCII letters, digits, '_' or '-'".to_string(),
            );
        }
        if self.title_text.trim().is_empty() || self.title_text.len() > MAX_TITLE_TEXT_LEN {
            return Err(format!(
                "title_text must be non-empty and at most {MAX_TITLE_TEXT_LEN} bytes"
            ));
        }
        if self.title_text.chars().any(char::is_control) {
            return Err("title_text must not contain control characters".to_string());
        }
        if self.subtitle_text.len() > MAX_SUBTITLE_TEXT_LEN {
            return Err(format!(
                "subtitle_text must be at most {MAX_SUBTITLE_TEXT_LEN} bytes"
            ));
        }
        if self.subtitle_text.chars().any(char::is_control) {
            return Err("subtitle_text must not contain control characters".to_string());
        }
        if !(MIN_DIMENSION..=MAX_DIMENSION).contains(&self.width)
            || !(MIN_DIMENSION..=MAX_DIMENSION).contains(&self.height)
        {
            return Err(format!(
                "dimensions {}x{} out of range {MIN_DIMENSION}..={MAX_DIMENSION}",
                self.width, self.height
            ));
        }
        if !(MIN_FPS..=MAX_FPS).contains(&self.fps) {
            return Err(format!(
                "fps {} out of range {MIN_FPS}..={MAX_FPS}",
                self.fps
            ));
        }
        if !(MIN_FRAME_COUNT..=MAX_FRAME_COUNT).contains(&self.frame_count) {
            return Err(format!(
                "frame_count {} out of range {MIN_FRAME_COUNT}..={MAX_FRAME_COUNT}",
                self.frame_count
            ));
        }
        Ok(())
    }
}

/// One composited straight sRGB8 RGBA frame plus its deterministic FNV-1a hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MographRenderedFrame {
    pub index: usize,
    pub timestamp_ticks: i64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub hash: u64,
}

/// Metadata for a keyframe PNG published into `AssetDb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MographKeyframeAsset {
    pub frame_index: usize,
    pub uri: String,
    pub asset_id: AssetId,
    pub png_bytes: Vec<u8>,
    pub frame_hash: u64,
    pub png_sha256: String,
}

/// Complete output of rendering and publishing a motion-graphics sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MographSequenceOutput {
    pub sequence_name: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frame_count: usize,
    pub frames: Vec<MographRenderedFrame>,
    pub keyframe_pngs: Vec<MographKeyframeAsset>,
    pub manifest_uri: String,
    pub manifest_asset_id: AssetId,
    pub manifest_json: String,
    pub sequence_hash: u64,
}

struct FrameAnimSample {
    slide_x: f64,
    slide_y: f64,
    opacity: f64,
    scale: f64,
    accent_trim: f64,
}

/// Converts a frame index at `fps` to timeline ticks, using exact rational `Rate` when available.
fn frame_to_ticks(frame_index: usize, fps: u32) -> Result<Time, String> {
    let idx = i64::try_from(frame_index).map_err(|_| "frame index overflow".to_string())?;
    if let Ok(rate) = Rate::new(i64::from(fps), 1) {
        return Time::from_frames(idx, rate).map_err(|e| format!("timeline tick overflow: {e:?}"));
    }
    let scaled = i128::from(idx) * i128::from(TICKS_PER_SECOND) / i128::from(fps);
    let ticks = i64::try_from(scaled).map_err(|_| "timeline tick overflow".to_string())?;
    Ok(Time(ticks))
}

/// Builds a validated `timeline::track::Timeline` and `AnimationDriver` for the overlay channels.
fn build_timeline_driver(
    spec: &MographSequenceSpec,
) -> Result<(Timeline, AnimationDriver), String> {
    let last_frame_tick = frame_to_ticks(spec.frame_count - 1, spec.fps)?.0;
    let end_tick = frame_to_ticks(spec.frame_count, spec.fps)?.0;
    if last_frame_tick <= 0 || end_tick <= last_frame_tick {
        return Err("timeline duration must span strictly positive ticks".to_string());
    }

    // Settle the main entrance move around 65% of the sequence, leaving a clean hold tail.
    let settle_tick = ((i128::from(last_frame_tick) * 65) / 100) as i64;
    let fade_tick = ((i128::from(last_frame_tick) * 45) / 100) as i64;
    let trim_tick = ((i128::from(last_frame_tick) * 80) / 100) as i64;
    let width = f64::from(spec.width);
    let height = f64::from(spec.height);

    let bezier_ease_out = |t0: i64, v0: f64, t1: i64, v1: f64, t_end: i64| -> Vec<Keyframe> {
        let dur = (t1 - t0) as f64;
        vec![
            Keyframe {
                time: Time(t0),
                value: v0,
                interp: Interp::Bezier,
                handles: Some([(0.0, 0.0), (0.22 * dur, 1.0)]),
            },
            Keyframe {
                time: Time(t1),
                value: v1,
                interp: Interp::Linear,
                handles: Some([(-0.70 * dur, 1.0), (0.0, 0.0)]),
            },
            Keyframe {
                time: Time(t_end),
                value: v1,
                interp: Interp::Step,
                handles: None,
            },
        ]
    };

    let channels = vec![
        Channel {
            target: "overlay.slide_x".to_string(),
            keys: bezier_ease_out(0, -0.32 * width, settle_tick, 0.0, last_frame_tick),
        },
        Channel {
            target: "overlay.slide_y".to_string(),
            keys: bezier_ease_out(0, 0.16 * height, settle_tick, 0.0, last_frame_tick),
        },
        Channel {
            target: "overlay.opacity".to_string(),
            keys: vec![
                Keyframe {
                    time: Time(0),
                    value: 0.25,
                    interp: Interp::Linear,
                    handles: None,
                },
                Keyframe {
                    time: Time(fade_tick),
                    value: 1.0,
                    interp: Interp::Linear,
                    handles: None,
                },
                Keyframe {
                    time: Time(last_frame_tick),
                    value: 1.0,
                    interp: Interp::Step,
                    handles: None,
                },
            ],
        },
        Channel {
            target: "overlay.scale".to_string(),
            keys: bezier_ease_out(0, 0.86, settle_tick, 1.0, last_frame_tick),
        },
        Channel {
            target: "overlay.accent_trim".to_string(),
            keys: bezier_ease_out(0, 0.15, trim_tick, 1.0, last_frame_tick),
        },
    ];

    let clip = Clip {
        start: Time(0),
        len: Time(end_tick),
        source: format!("media://mograph/{}", spec.sequence_name),
        source_offset: Time(0),
        name: format!("{}_lower_third", spec.sequence_name),
    };

    let timeline = Timeline {
        tracks: vec![Track {
            id: 1,
            kind: "animation".to_string(),
            name: format!("{}/overlay", spec.sequence_name),
            clips: vec![clip.clone()],
            channels: channels.clone(),
        }],
    };

    let driver = AnimationDriver::new(clip, channels)
        .map_err(|e| format!("failed to build timeline AnimationDriver: {e:?}"))?;
    Ok((timeline, driver))
}

fn evaluate_frame_anim(
    driver: &AnimationDriver,
    frame_index: usize,
    fps: u32,
) -> Result<(Time, FrameAnimSample), String> {
    let start = frame_to_ticks(frame_index, fps)?;
    let end = frame_to_ticks(frame_index + 1, fps)?;
    let mut vals = [0.0_f64; 5];
    driver
        .evaluate(start..end, &mut vals)
        .map_err(|e| format!("timeline evaluate failed at frame {frame_index}: {e:?}"))?;
    Ok((
        start,
        FrameAnimSample {
            slide_x: vals[0],
            slide_y: vals[1],
            opacity: vals[2].clamp(0.0, 1.0),
            scale: vals[3].max(0.05),
            accent_trim: vals[4].clamp(0.0, 1.0),
        },
    ))
}

/// Builds the layered `MotionComp` for a single frame using timeline-evaluated parameters.
fn build_overlay_comp(
    spec: &MographSequenceSpec,
    duration_sec: f64,
    anim: &FrameAnimSample,
) -> Result<(MotionComp, BTreeMap<usize, TransformTrack>), String> {
    let w = spec.width as usize;
    let h = spec.height as usize;
    let mut comp = MotionComp::new(
        w,
        h,
        MAX_DIMENSION as usize,
        MAX_COMP_LAYERS,
        MAX_COMP_EXPR_OPS,
        duration_sec.max(1.0 / f64::from(spec.fps)),
    )
    .map_err(|e| e.to_string())?;
    comp.set_background([0, 0, 0, 0]);

    let wf = f64::from(spec.width);
    let hf = f64::from(spec.height);
    let card_w = (wf * 0.80).max(16.0);
    let card_h = (hf * 0.30).max(10.0);
    let anchor_x = wf * 0.50;
    let anchor_y = hf * 0.72;

    // Layer 0: root lower-third backing card.
    comp.add_layer(MotionLayer {
        id: 0,
        parent: None,
        transform: Transform2D {
            tx: anchor_x,
            ty: anchor_y,
            sx: 1.0,
            sy: 1.0,
            rot_rad: 0.0,
        },
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::RectShape {
            width: card_w,
            height: card_h,
            trim_start: 0.0,
            trim_end: 1.0,
            rgba: [18, 24, 36, 224],
        },
    })
    .map_err(|e| e.to_string())?;

    // Layer 1: animated accent bar along the left edge / top rule.
    let bar_h = (card_h * 0.16).max(2.0);
    comp.add_layer(MotionLayer {
        id: 1,
        parent: Some(0),
        transform: Transform2D {
            tx: 0.0,
            ty: -card_h * 0.5 + bar_h * 0.5,
            sx: 1.0,
            sy: 1.0,
            rot_rad: 0.0,
        },
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::RectShape {
            width: card_w,
            height: bar_h,
            trim_start: 0.0,
            trim_end: anim.accent_trim,
            rgba: spec.accent_rgba,
        },
    })
    .map_err(|e| e.to_string())?;

    // Layer 2: vector L-bracket accent path with animated arc-length trim.
    let mut bracket = VectorPath::new();
    let bx0 = (-card_w * 0.48) as f32;
    let bx1 = (-card_w * 0.36) as f32;
    let by0 = (-card_h * 0.38) as f32;
    let by1 = (card_h * 0.38) as f32;
    bracket.move_to(bx1, by0);
    bracket.line_to(bx0, by0);
    bracket.line_to(bx0, by1);
    bracket.line_to(bx1, by1);
    comp.add_layer(MotionLayer {
        id: 2,
        parent: Some(0),
        transform: Transform2D::default(),
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::VectorPath {
            path: bracket,
            trim: TrimPath {
                start: 0.0,
                end: anim.accent_trim,
                offset: 0.0,
                mode: TrimMode::Simultaneous,
            },
            trim_start_expr: None,
            trim_end_expr: None,
            trim_offset_expr: None,
            fill_rgba: None,
            fill_rule: vector2d::path::FillRule::NonZero,
            stroke_rgba: Some(spec.accent_rgba),
            stroke_style: StrokeStyle {
                width: (card_h * 0.08).clamp(1.5, 6.0) as f32,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 1.0,
        },
    })
    .map_err(|e| e.to_string())?;

    // Layer 3: title text animator (staggered per-glyph blocks, no external font required).
    let title_chars = spec.title_text.chars().count().max(1) as f64;
    let title_usable_w = card_w * 0.78;
    let title_adv = (title_usable_w / title_chars).clamp(1.5, card_h * 0.34);
    let title_size = (title_adv * 0.72).clamp(2.0, card_h * 0.28);
    let title_x = -0.5 * (title_chars - 1.0) * title_adv;
    let title_y = if spec.subtitle_text.is_empty() {
        card_h * 0.06
    } else {
        -card_h * 0.08
    };
    comp.add_layer(MotionLayer {
        id: 3,
        parent: Some(0),
        transform: Transform2D {
            tx: title_x,
            ty: title_y,
            sx: 1.0,
            sy: 1.0,
            rot_rad: 0.0,
        },
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::TextAnimator {
            text: spec.title_text.clone(),
            glyph_advance: title_adv,
            glyph_size: title_size,
            stagger_per_glyph: (duration_sec * 0.03).max(1e-4),
            anim_duration: (duration_sec * 0.35).max(1e-3),
            lift_y: -card_h * 0.14,
            rgba: [244, 246, 250, 255],
        },
    })
    .map_err(|e| e.to_string())?;

    let mut tracks = BTreeMap::new();
    let root_scale = KeyframeTrack::constant(anim.scale).map_err(|e| e.to_string())?;
    let opacity_track = KeyframeTrack::constant(anim.opacity).map_err(|e| e.to_string())?;
    tracks.insert(
        0,
        TransformTrack::new()
            .with_sx(root_scale.clone())
            .with_sy(root_scale)
            .with_opacity(opacity_track.clone()),
    );
    tracks.insert(1, TransformTrack::new().with_opacity(opacity_track.clone()));
    tracks.insert(2, TransformTrack::new().with_opacity(opacity_track.clone()));
    tracks.insert(3, TransformTrack::new().with_opacity(opacity_track.clone()));

    // Layer 4: optional subtitle text animator.
    if !spec.subtitle_text.is_empty() {
        let sub_chars = spec.subtitle_text.chars().count().max(1) as f64;
        let sub_usable_w = card_w * 0.74;
        let sub_adv = (sub_usable_w / sub_chars).clamp(1.2, card_h * 0.22);
        let sub_size = (sub_adv * 0.65).clamp(1.5, card_h * 0.17);
        let sub_x = -0.5 * (sub_chars - 1.0) * sub_adv;
        comp.add_layer(MotionLayer {
            id: 4,
            parent: Some(0),
            transform: Transform2D {
                tx: sub_x,
                ty: card_h * 0.24,
                sx: 1.0,
                sy: 1.0,
                rot_rad: 0.0,
            },
            tx_expr: None,
            ty_expr: None,
            content: LayerContent::TextAnimator {
                text: spec.subtitle_text.clone(),
                glyph_advance: sub_adv,
                glyph_size: sub_size,
                stagger_per_glyph: (duration_sec * 0.025).max(1e-4),
                anim_duration: (duration_sec * 0.30).max(1e-3),
                lift_y: -card_h * 0.10,
                rgba: [198, 210, 226, 255],
            },
        })
        .map_err(|e| e.to_string())?;
        tracks.insert(4, TransformTrack::new().with_opacity(opacity_track));
    }

    Ok((comp, tracks))
}

/// Converts premultiplied sRGB8 RGBA pixels (from `motion_graphics`) to straight linear `f32` RGBA.
fn premul_srgb8_to_linear_straight(pixels: &[[u8; 4]]) -> Vec<[f32; 4]> {
    pixels
        .iter()
        .map(|p| {
            let a = p[3];
            if a == 0 {
                return [0.0, 0.0, 0.0, 0.0];
            }
            let af = f32::from(a) / 255.0;
            let inv = 1.0 / af;
            let r = (f32::from(p[0]) / 255.0 * inv).clamp(0.0, 1.0);
            let g = (f32::from(p[1]) / 255.0 * inv).clamp(0.0, 1.0);
            let b = (f32::from(p[2]) / 255.0 * inv).clamp(0.0, 1.0);
            [
                srgb_to_linear_f32(r),
                srgb_to_linear_f32(g),
                srgb_to_linear_f32(b),
                af,
            ]
        })
        .collect()
}

/// Converts straight linear `f32` RGBA `ImageRgba` into packed straight sRGB8 RGBA bytes.
fn linear_image_to_srgb8_bytes(img: &ImageRgba) -> Vec<u8> {
    let mut out = Vec::with_capacity(img.pixels.len() * 4);
    for p in &img.pixels {
        out.push(linear_to_srgb_u8(p[0]));
        out.push(linear_to_srgb_u8(p[1]));
        out.push(linear_to_srgb_u8(p[2]));
        out.push((p[3].clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    out
}

fn build_bg_plate_linear(spec: &MographSequenceSpec) -> Result<ImageRgba, String> {
    let w = spec.width as usize;
    let h = spec.height as usize;
    let bg = [
        srgb_to_linear_f32(f32::from(spec.bg_rgba[0]) / 255.0),
        srgb_to_linear_f32(f32::from(spec.bg_rgba[1]) / 255.0),
        srgb_to_linear_f32(f32::from(spec.bg_rgba[2]) / 255.0),
        f32::from(spec.bg_rgba[3]) / 255.0,
    ];
    ImageRgba::filled(w, h, MAX_DIMENSION as usize, bg).map_err(|e| e.to_string())
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn build_manifest_json(
    spec: &MographSequenceSpec,
    sequence_hash: u64,
    frames: &[MographRenderedFrame],
    keyframes: &[MographKeyframeAsset],
) -> String {
    let mut out = String::with_capacity(512 + frames.len() * 24 + keyframes.len() * 180);
    let _ = writeln!(out, "{{");
    let _ = writeln!(out, "  \"schema\": \"{MANIFEST_SCHEMA}\",");
    let _ = writeln!(
        out,
        "  \"sequence_name\": \"{}\",",
        json_escape(&spec.sequence_name)
    );
    let _ = writeln!(
        out,
        "  \"title_text\": \"{}\",",
        json_escape(&spec.title_text)
    );
    let _ = writeln!(
        out,
        "  \"subtitle_text\": \"{}\",",
        json_escape(&spec.subtitle_text)
    );
    let _ = writeln!(out, "  \"width\": {},", spec.width);
    let _ = writeln!(out, "  \"height\": {},", spec.height);
    let _ = writeln!(out, "  \"fps\": {},", spec.fps);
    let _ = writeln!(out, "  \"frame_count\": {},", spec.frame_count);
    let _ = writeln!(
        out,
        "  \"bg_rgba\": [{}, {}, {}, {}],",
        spec.bg_rgba[0], spec.bg_rgba[1], spec.bg_rgba[2], spec.bg_rgba[3]
    );
    let _ = writeln!(
        out,
        "  \"accent_rgba\": [{}, {}, {}, {}],",
        spec.accent_rgba[0], spec.accent_rgba[1], spec.accent_rgba[2], spec.accent_rgba[3]
    );
    let _ = writeln!(out, "  \"sequence_hash\": \"{sequence_hash:016x}\",");
    let _ = write!(out, "  \"frame_hashes\": [");
    for (i, frame) in frames.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "\"{:016x}\"", frame.hash);
    }
    let _ = writeln!(out, "],");
    let _ = writeln!(out, "  \"keyframes\": [");
    for (i, kf) in keyframes.iter().enumerate() {
        let comma = if i + 1 < keyframes.len() { "," } else { "" };
        let _ = writeln!(
            out,
            "    {{\"frame_index\": {}, \"uri\": \"{}\", \"frame_hash\": \"{:016x}\", \"png_sha256\": \"{}\", \"byte_len\": {}}}{}",
            kf.frame_index,
            json_escape(&kf.uri),
            kf.frame_hash,
            kf.png_sha256,
            kf.png_bytes.len(),
            comma
        );
    }
    let _ = writeln!(out, "  ]");
    out.push('}');
    out
}

/// Computes the deduplicated keyframe indices (first, mid, last) for PNG publication.
fn keyframe_indices(frame_count: usize) -> Vec<usize> {
    let first = 0;
    let mid = frame_count / 2;
    let last = frame_count - 1;
    let mut out = Vec::with_capacity(3);
    for idx in [first, mid, last] {
        if !out.contains(&idx) {
            out.push(idx);
        }
    }
    out
}

fn is_frame_non_blank(rgba: &[u8]) -> bool {
    rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0)
        && rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 0 || p[1] > 0 || p[2] > 0)
}

/// Renders an animated motion-graphics overlay sequence driven by `timeline` keyframes,
/// composites each frame over the background plate via `compositor`, verifies non-blank
/// animated output, encodes keyframe PNGs (first, mid, last), and publishes them plus a
/// canonical JSON manifest into `db`.
pub fn render_mograph_sequence(
    spec: &MographSequenceSpec,
    db: &mut AssetDb,
) -> Result<MographSequenceOutput, String> {
    spec.validate()?;

    let (timeline, driver) = build_timeline_driver(spec)?;
    if timeline.tracks.is_empty() {
        return Err("timeline track missing".to_string());
    }

    let bg_plate = build_bg_plate_linear(spec)?;
    let bg_only_bytes = linear_image_to_srgb8_bytes(&bg_plate);
    let bg_only_hash = fnv1a64(&bg_only_bytes);
    let expected_len = (spec.width as usize)
        .checked_mul(spec.height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "frame byte size overflow".to_string())?;

    let w = spec.width as usize;
    let h = spec.height as usize;
    let duration_sec = (spec.frame_count - 1) as f64 / f64::from(spec.fps);

    let mut graph = CompGraph::new(MAX_GRAPH_NODES);
    let bg_node = graph
        .add_node(CompOp::Source(bg_plate))
        .map_err(|e| e.to_string())?;
    let placeholder_fg = ImageRgba::filled(w, h, MAX_DIMENSION as usize, [0.0, 0.0, 0.0, 0.0])
        .map_err(|e| e.to_string())?;
    let fg_node = graph
        .add_node(CompOp::Source(placeholder_fg))
        .map_err(|e| e.to_string())?;
    let over_node = graph
        .add_node(CompOp::TransformOver {
            bg: bg_node,
            fg: fg_node,
            dx: 0.0,
            dy: 0.0,
        })
        .map_err(|e| e.to_string())?;

    let mut frames = Vec::with_capacity(spec.frame_count);
    let mut seq_hash_input = Vec::with_capacity(spec.frame_count * 8);
    let mut any_overlay_visible = false;

    for frame_index in 0..spec.frame_count {
        let (timestamp, anim) = evaluate_frame_anim(&driver, frame_index, spec.fps)?;
        let t_sec = frame_index as f64 / f64::from(spec.fps);
        let (comp, tracks) = build_overlay_comp(spec, duration_sec, &anim)?;
        let overlay_premul = comp
            .render_frame_with_tracks(t_sec, &tracks)
            .map_err(|e| format!("motion_graphics render failed at frame {frame_index}: {e}"))?;
        let overlay_linear = premul_srgb8_to_linear_straight(&overlay_premul);
        let fg_img = ImageRgba::from_pixels(w, h, MAX_DIMENSION as usize, overlay_linear)
            .map_err(|e| e.to_string())?;

        graph
            .set_op(fg_node, CompOp::Source(fg_img))
            .map_err(|e| e.to_string())?;
        graph
            .set_op(
                over_node,
                CompOp::TransformOver {
                    bg: bg_node,
                    fg: fg_node,
                    dx: anim.slide_x,
                    dy: anim.slide_y,
                },
            )
            .map_err(|e| e.to_string())?;
        let composited = graph
            .eval(over_node)
            .map_err(|e| format!("compositor eval failed at frame {frame_index}: {e}"))?;

        let rgba = linear_image_to_srgb8_bytes(&composited);
        if rgba.len() != expected_len {
            return Err(format!(
                "frame {frame_index} RGBA length {} != expected {expected_len}",
                rgba.len()
            ));
        }
        if !is_frame_non_blank(&rgba) {
            return Err(format!("frame {frame_index} rendered blank"));
        }

        let hash = fnv1a64(&rgba);
        if hash != bg_only_hash {
            any_overlay_visible = true;
        }
        seq_hash_input.extend_from_slice(&hash.to_le_bytes());

        frames.push(MographRenderedFrame {
            index: frame_index,
            timestamp_ticks: timestamp.0,
            width: spec.width,
            height: spec.height,
            rgba,
            hash,
        });
    }

    if !any_overlay_visible {
        return Err("rendered sequence contains no visible motion-graphics overlay".to_string());
    }

    let first_hash = frames[0].hash;
    let mid_index = spec.frame_count / 2;
    let last_index = spec.frame_count - 1;
    let mid_hash = frames[mid_index].hash;
    let last_hash = frames[last_index].hash;
    if first_hash == last_hash && first_hash == mid_hash {
        return Err("sequence did not animate across timeline frames".to_string());
    }

    let sequence_hash = fnv1a64(&seq_hash_input);
    let mut keyframe_pngs = Vec::new();
    for idx in keyframe_indices(spec.frame_count) {
        let frame = &frames[idx];
        let png_bytes = export_rgba_png_bytes(spec.width, spec.height, &frame.rgba)?;
        let uri = format!("media://mograph/{}/frame_{idx}.png", spec.sequence_name);
        let png_sha256 = sha256_hex(&png_bytes);
        let mut meta = BTreeMap::new();
        meta.insert("format".to_string(), "png".to_string());
        meta.insert("sequence".to_string(), spec.sequence_name.clone());
        meta.insert("width".to_string(), spec.width.to_string());
        meta.insert("height".to_string(), spec.height.to_string());
        meta.insert("fps".to_string(), spec.fps.to_string());
        meta.insert("frame_index".to_string(), idx.to_string());
        meta.insert("frame_hash".to_string(), format!("{:016x}", frame.hash));
        meta.insert("png_sha256".to_string(), png_sha256.clone());

        let asset_id = db.upsert(uri.clone(), AssetKind::Texture, png_bytes.clone(), meta);
        keyframe_pngs.push(MographKeyframeAsset {
            frame_index: idx,
            uri,
            asset_id,
            png_bytes,
            frame_hash: frame.hash,
            png_sha256,
        });
    }

    let manifest_json = build_manifest_json(spec, sequence_hash, &frames, &keyframe_pngs);
    let manifest_uri = format!("media://mograph/{}/manifest.json", spec.sequence_name);
    let mut manifest_meta = BTreeMap::new();
    manifest_meta.insert("format".to_string(), "json".to_string());
    manifest_meta.insert("schema".to_string(), MANIFEST_SCHEMA.to_string());
    manifest_meta.insert("sequence".to_string(), spec.sequence_name.clone());
    manifest_meta.insert("width".to_string(), spec.width.to_string());
    manifest_meta.insert("height".to_string(), spec.height.to_string());
    manifest_meta.insert("fps".to_string(), spec.fps.to_string());
    manifest_meta.insert("frame_count".to_string(), spec.frame_count.to_string());
    manifest_meta.insert("sequence_hash".to_string(), format!("{sequence_hash:016x}"));

    let manifest_asset_id = db.upsert(
        manifest_uri.clone(),
        AssetKind::Generic,
        manifest_json.as_bytes().to_vec(),
        manifest_meta,
    );
    for kf in &keyframe_pngs {
        db.add_dependency(manifest_asset_id, kf.asset_id)
            .map_err(|e| format!("failed to link manifest dependency: {e}"))?;
    }

    Ok(MographSequenceOutput {
        sequence_name: spec.sequence_name.clone(),
        width: spec.width,
        height: spec.height,
        fps: spec.fps,
        frame_count: spec.frame_count,
        frames,
        keyframe_pngs,
        manifest_uri,
        manifest_asset_id,
        manifest_json,
        sequence_hash,
    })
}
