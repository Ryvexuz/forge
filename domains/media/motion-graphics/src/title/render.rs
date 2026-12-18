use super::Title;
use crate::scene::{LayerContent, MotionComp, MotionLayer, Transform2D};
use crate::shaped_text::{GlyphAnimator, ShapedTextStyle};
use crate::trim::{TrimMode, TrimPath};
use color::linear::{linear_to_srgb_u8, srgb_to_linear_f32};
use mediaio::{
    video::VideoFrame,
    yuv::{rgb_to_yuv_bt709_limited, yuv_bt709_limited_pixel},
};
use text::{
    font::{FontFace, OutlineCmd},
    shape::{ScriptTag, TextDirection, shape_run},
};
use timeline::time::Time;
use vector2d::{
    geom::Matrix,
    paint::Color,
    path::{FillRule, Path},
    render::render,
    scene::{DrawCmd, PaintRef, Scene},
    stroke::StrokeStyle,
};

struct Card {
    left: usize,
    top: usize,
    w: usize,
    h: usize,
    pixels: Vec<u8>,
}

fn rectangle(x: f32, y: f32, w: f32, h: f32) -> Path {
    let mut p = Path::new();
    p.move_to(x, y);
    p.line_to(x + w, y);
    p.line_to(x + w, y + h);
    p.line_to(x, y + h);
    p.close();
    p
}

fn disc(x: f32, y: f32, r: f32) -> Path {
    let mut p = Path::new();
    let k = 0.552_284_8 * r;
    p.move_to(x + r, y);
    p.cubic_to(x + r, y + k, x + k, y + r, x, y + r);
    p.cubic_to(x - k, y + r, x - r, y + k, x - r, y);
    p.cubic_to(x - r, y - k, x - k, y - r, x, y - r);
    p.cubic_to(x + k, y - r, x + r, y - k, x + r, y);
    p.close();
    p
}

fn letters(
    face: &FontFace,
    text: &str,
    baseline: f32,
    em: f32,
    spacing: f32,
) -> Result<Path, String> {
    let mut p = Path::new();
    let glyphs = shape_run(face, text, ScriptTag::Latin, TextDirection::Ltr, &[])
        .map_err(|e| e.to_string())?;
    let advance = glyphs.iter().map(|g| g.x_advance as f32).sum::<f32>()
        / f32::from(face.units_per_em())
        + spacing * glyphs.len() as f32;
    let size = em.min(2.69 / advance);
    let scale = size / f32::from(face.units_per_em());
    let mut pen = 1.08;
    for g in glyphs {
        if g.glyph_id == 0 {
            return Err("missing title glyph".into());
        }
        let x = |u: f32| pen + (u + g.x_offset as f32) * scale;
        let y = |v: f32| baseline - (v + g.y_offset as f32) * scale;
        if let Some(contour) = face.outline_glyph(g.glyph_id) {
            if contour.len() + p.cmds.len() > 8192 {
                return Err("title outline budget exceeded".into());
            }
            for cmd in contour {
                match cmd {
                    OutlineCmd::MoveTo(a, b) => p.move_to(x(a), y(b)),
                    OutlineCmd::LineTo(a, b) => p.line_to(x(a), y(b)),
                    OutlineCmd::QuadTo(a, b, c, d) => p.quad_to(x(a), y(b), x(c), y(d)),
                    OutlineCmd::CubicTo(a, b, c, d, e, f) => {
                        p.cubic_to(x(a), y(b), x(c), y(d), x(e), y(f))
                    }
                    OutlineCmd::Close => p.close(),
                }
            }
        } else if text.as_bytes().get(g.cluster as usize) != Some(&b' ') {
            return Err("missing title outline".into());
        }
        pen += scale * g.x_advance as f32 + size * spacing;
    }
    if p.cmds.is_empty() {
        return Err("title has no outlines".into());
    }
    Ok(p)
}

fn paint_pixel(bg: &mut [u8; 4], fg: &[u8; 4]) {
    use color::linear::{linear_to_srgb_f64, srgb_to_linear_f64};

    if fg[3] == 0 {
        return;
    }
    if fg[3] == 255 || bg[3] == 0 {
        *bg = *fg;
        return;
    }

    // Keep the weighted sum in f64 through sRGB encoding. An intermediate
    // f32 rounding can move a channel across a half-code boundary.
    let unit = |v| f64::from(v) / 255.;
    let linear = |v| srgb_to_linear_f64(unit(v));
    let src = unit(fg[3]);
    let dst = unit(bg[3]) * (1. - src);
    let alpha = src + dst;
    for i in 0..3 {
        let rgb = (linear(fg[i]) * src + linear(bg[i]) * dst) / alpha;
        bg[i] = (linear_to_srgb_f64(rgb) * 255.).round() as u8;
    }
    bg[3] = (alpha * 255.).round() as u8;
}

impl Title {
    /// Use a 4:1 card in the lower left, keeping outer edges on chroma cells.
    fn card(&self, at: Time, width: u32, height: u32) -> Result<Option<Card>, String> {
        if !(160..=3840).contains(&width)
            || !(90..=2160).contains(&height)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
        {
            return Err("expected even 160x90 to 3840x2160 canvas".into());
        }
        if at.0 < self.spec.start_tick {
            return Ok(None);
        }
        let local = at.0 - self.spec.start_tick;
        if local >= self.duration().0 {
            return Ok(None);
        }
        let amount = self
            .motion
            .evaluate(local as f64)
            .map_err(|e| format!("title curve: {e:?}"))? as f32;
        let orbit = self.phase(local)? as f32;
        if amount == 0. {
            return Ok(None);
        }
        let h = ((height / 4).min(width / 6).min(256)) & !1;
        let w = h * 4;
        let left = (width / 15) & !1;
        let up = (amount * h as f32 * 0.28).round() as u32;
        let top = (height - h - height / 16 - up) & !1;
        let mut scene = Scene::new(w, h, Color::TRANSPARENT);
        let mut fill = |id: &str, path: Path, color: Color| {
            scene.commands.push(DrawCmd::Fill {
                id: id.into(),
                path,
                fill_rule: FillRule::NonZero,
                opacity: 1.,
                clip: None,
                transform: Matrix::scale(h as f32, h as f32),
                paint: PaintRef::Solid(color),
            });
        };
        let ink = Color::from_rgba8(11, 27, 46, 255);
        let ocean = Color::from_rgba8(107, 226, 209, 255);
        let gold = Color::from_rgba8(255, 174, 79, 255);
        fill("backdrop", rectangle(0., 0., 4., 1.), ink);
        fill("sun", disc(0.51, 0.48 - 0.055 * orbit, 0.277), gold);
        fill("horizon", rectangle(0.12, 0.55, 0.78, 0.4), ink);
        for (i, length) in [0.74, 0.58, 0.36].into_iter().enumerate() {
            fill(
                &format!("wave{i}"),
                rectangle(
                    0.51 - length * 0.5 + 0.018 * orbit,
                    0.56 + i as f32 * 0.092,
                    length,
                    0.035,
                ),
                ocean,
            );
        }
        fill("divider", rectangle(0.94, 0.22, 0.008, 0.56), ocean);
        fill(
            "heading",
            letters(&self.face, &self.spec.heading, 0.555, 0.51, 0.035)?,
            Color::from_rgba8(255, 246, 221, 255),
        );
        fill(
            "caption",
            letters(&self.face, &self.spec.caption, 0.805, 0.205, 0.20)?,
            ocean,
        );
        fill("progress", rectangle(0., 0.968, 4. * amount, 0.032), gold);
        // Vector2D produces premultiplied sRGB. The opaque card background
        // makes RGB straight before we apply the group opacity once.
        let mut pixels = render(&scene, w, h)
            .map_err(|e| format!("title raster: {e:?}"))?
            .data;
        for p in pixels.as_chunks_mut::<4>().0 {
            p[3] = (amount * f32::from(p[3])).round() as u8;
            if p[3] == 0 {
                *p = [0; 4];
            }
        }
        Ok(Some(Card {
            left: left as usize,
            top: top as usize,
            w: w as usize,
            h: h as usize,
            pixels,
        }))
    }

    /// Straight sRGB8 RGBA, transparent black outside the title.
    pub fn frame(&self, at: Time, width: u32, height: u32) -> Result<Vec<u8>, String> {
        let card = self.card(at, width, height)?;
        let mut output = vec![0; (width * height * 4) as usize];
        if let Some(c) = card {
            for (y, row) in c.pixels.chunks_exact(c.w * 4).enumerate() {
                let a = ((y + c.top) * width as usize + c.left) * 4;
                output[a..a + row.len()].copy_from_slice(row);
            }
        }
        Ok(output)
    }

    /// Paint the card over tightly packed, straight sRGB8 RGBA in linear light.
    /// Supply the absolute edit tick, including when rendering a subrange.
    /// The instant must map exactly to a platform tick. On error all bytes
    /// are unchanged. Canvas bounds are the same as for [`Self::frame`].
    pub fn paint_rgba8(
        &self,
        edit_tick: u64,
        ticks_per_second: u64,
        width: u32,
        height: u32,
        rgba: &mut [u8],
    ) -> Result<(), String> {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4));
        if len != Some(rgba.len()) {
            return Err("invalid title RGBA buffer length".into());
        }
        if ticks_per_second == 0 {
            return Err("expected a positive edit clock".into());
        }
        // The product of a u64 tick and the i64 clock always fits in i128.
        let scaled = i128::from(edit_tick) * i128::from(timeline::time::TICKS_PER_SECOND);
        let clock = i128::from(ticks_per_second);
        if scaled % clock != 0 {
            return Err("edit time needs fractional timeline ticks".into());
        }
        let at = Time(i64::try_from(scaled / clock).map_err(|_| "edit time out of range")?);
        let Some(c) = self.card(at, width, height)? else {
            return Ok(());
        };

        let (pixels, _) = rgba.as_chunks_mut::<4>();
        let (card, _) = c.pixels.as_chunks::<4>();
        for (y, row) in card.chunks_exact(c.w).enumerate() {
            let start = (c.top + y) * width as usize + c.left;
            let dst = &mut pixels[start..start + c.w];
            for (bg, fg) in dst.iter_mut().zip(row) {
                paint_pixel(bg, fg);
            }
        }
        Ok(())
    }

    /// MovieQueue callback for limited BT.709 planes with sRGB transfer.
    /// Only the card region is rasterized. Blend in linear light then average
    /// all four pixels of each affected 4:2:0 chroma cell.
    pub fn paint(&self, at: Time, frame: &mut VideoFrame) -> Result<(), String> {
        if !frame.is_valid_layout() {
            return Err("invalid movie frame layout".into());
        }
        let Some(c) = self.card(at, frame.width, frame.height)? else {
            return Ok(());
        };
        let width = frame.width as usize;
        let linear = |x: u8| srgb_to_linear_f32(f32::from(x) / 255.);
        for y in (0..c.h).step_by(2) {
            for x in (0..c.w).step_by(2) {
                let index = (y + c.top) * width + x + c.left;
                let cell = (y + c.top) / 2 * (width / 2) + (x + c.left) / 2;
                let (u, v) = (frame.u[cell], frame.v[cell]);
                let (mut cb, mut cr) = (0u16, 0u16);
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let i = index + dx + dy * width;
                    let j = ((y + dy) * c.w + x + dx) * 4;
                    let p = &c.pixels[j..j + 4];
                    if p[3] == 0 {
                        cb += u16::from(u);
                        cr += u16::from(v);
                        continue;
                    }
                    let bg = yuv_bt709_limited_pixel(frame.y[i], u, v);
                    let alpha = f32::from(p[3]) / 255.;
                    let blend = |i: usize| {
                        linear_to_srgb_u8(linear(bg[i]) * (1. - alpha) + linear(p[i]) * alpha)
                    };
                    let (luma, b, d) = rgb_to_yuv_bt709_limited(blend(0), blend(1), blend(2));
                    frame.y[i] = luma;
                    cb += u16::from(b);
                    cr += u16::from(d);
                }
                frame.u[cell] = ((cb + 2) / 4) as u8;
                frame.v[cell] = ((cr + 2) / 4) as u8;
            }
        }
        Ok(())
    }

    /// Lowers this title card at time `at` into a unified multi-layer [`MotionComp`]
    /// using `vector2d` Bezier/trim-path shapes and `text::shape_run` shaped text layers.
    pub fn to_motion_comp(
        &self,
        at: Time,
        width: u32,
        height: u32,
    ) -> Result<Option<MotionComp>, String> {
        if !(160..=3840).contains(&width)
            || !(90..=2160).contains(&height)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
        {
            return Err("expected even 160x90 to 3840x2160 canvas".into());
        }
        if at.0 < self.spec.start_tick {
            return Ok(None);
        }
        let local = at.0 - self.spec.start_tick;
        if local >= self.duration().0 {
            return Ok(None);
        }
        let amount = self
            .motion
            .evaluate(local as f64)
            .map_err(|e| format!("title curve: {e:?}"))?;
        let orbit = self.phase(local)?;
        if amount == 0.0 {
            return Ok(None);
        }

        let h = ((height / 4).min(width / 6).min(256)) & !1;
        let left = (width / 15) & !1;
        let up = (amount as f32 * h as f32 * 0.28).round() as u32;
        let top = (height - h - height / 16 - up) & !1;
        let scale = f64::from(h);

        let dur_s = (self.duration().0 as f64 / timeline::time::TICKS_PER_SECOND as f64).max(1e-3);
        let mut comp = MotionComp::new(width as usize, height as usize, 3840, 64, 256, dur_s)
            .map_err(|e| e.to_string())?;
        comp.set_background([0, 0, 0, 0]);
        comp.add_font(self.face.clone());

        let card_xform = Transform2D {
            tx: f64::from(left),
            ty: f64::from(top),
            sx: scale,
            sy: scale,
            rot_rad: 0.0,
        };

        let mut next_id = 0_usize;
        let mut add_fill = |path: Path, rgba: [u8; 4], trim: TrimPath| -> Result<(), String> {
            let id = next_id;
            next_id += 1;
            comp.add_layer(MotionLayer {
                id,
                parent: None,
                transform: card_xform,
                tx_expr: None,
                ty_expr: None,
                content: LayerContent::VectorPath {
                    path,
                    trim,
                    trim_start_expr: None,
                    trim_end_expr: None,
                    trim_offset_expr: None,
                    fill_rgba: Some(rgba),
                    fill_rule: FillRule::NonZero,
                    stroke_rgba: None,
                    stroke_style: StrokeStyle::default(),
                    opacity: amount,
                },
            })
            .map_err(|e| e.to_string())
        };

        let ink = [11, 27, 46, 255];
        let ocean = [107, 226, 209, 255];
        let gold = [255, 174, 79, 255];
        let full = TrimPath::default();

        add_fill(rectangle(0., 0., 4., 1.), ink, full)?;
        add_fill(disc(0.51, 0.48 - 0.055 * orbit as f32, 0.277), gold, full)?;
        add_fill(rectangle(0.12, 0.55, 0.78, 0.4), ink, full)?;
        for (i, length) in [0.74_f32, 0.58, 0.36].into_iter().enumerate() {
            add_fill(
                rectangle(
                    0.51 - length * 0.5 + 0.018 * orbit as f32,
                    0.56 + i as f32 * 0.092,
                    length,
                    0.035,
                ),
                ocean,
                full,
            )?;
        }
        add_fill(rectangle(0.94, 0.22, 0.008, 0.56), ocean, full)?;

        // Progress stroke animated with trim-path end = amount.
        let mut prog_path = Path::new();
        prog_path.move_to(0.0, 0.984);
        prog_path.line_to(4.0, 0.984);
        let prog_id = next_id;
        next_id += 1;
        comp.add_layer(MotionLayer {
            id: prog_id,
            parent: None,
            transform: card_xform,
            tx_expr: None,
            ty_expr: None,
            content: LayerContent::VectorPath {
                path: prog_path,
                trim: TrimPath::new(0.0, amount, 0.0, TrimMode::Sequential),
                trim_start_expr: None,
                trim_end_expr: None,
                trim_offset_expr: None,
                fill_rgba: None,
                fill_rule: FillRule::NonZero,
                stroke_rgba: Some(gold),
                stroke_style: StrokeStyle {
                    width: 0.032,
                    ..StrokeStyle::default()
                },
                opacity: amount,
            },
        })
        .map_err(|e| e.to_string())?;

        // Heading and caption as shaped text layers in pixel space.
        let static_anim = GlyphAnimator {
            stagger_per_glyph: 0.0,
            anim_duration: 1.0,
            start_opacity: 1.0,
            end_opacity: 1.0,
            ..GlyphAnimator::default()
        };
        for (text_str, baseline_norm, em_norm, spacing_norm, rgba) in [
            (
                &self.spec.heading,
                0.555_f64,
                0.51_f64,
                0.035_f64,
                [255, 246, 221, 255],
            ),
            (&self.spec.caption, 0.805_f64, 0.205_f64, 0.20_f64, ocean),
        ] {
            let id = next_id;
            next_id += 1;
            let mut style = ShapedTextStyle::new(text_str.clone(), em_norm * scale, rgba);
            style.animator = GlyphAnimator {
                start_tracking: spacing_norm * em_norm * scale,
                end_tracking: spacing_norm * em_norm * scale,
                ..static_anim
            };
            comp.add_layer(MotionLayer {
                id,
                parent: None,
                transform: Transform2D {
                    tx: f64::from(left) + 1.08 * scale,
                    ty: f64::from(top) + baseline_norm * scale,
                    sx: 1.0,
                    sy: 1.0,
                    rot_rad: 0.0,
                },
                tx_expr: None,
                ty_expr: None,
                content: LayerContent::ShapedText {
                    style,
                    opacity: amount,
                },
            })
            .map_err(|e| e.to_string())?;
        }

        Ok(Some(comp))
    }
}
