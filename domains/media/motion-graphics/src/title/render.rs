use super::Title;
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
}
