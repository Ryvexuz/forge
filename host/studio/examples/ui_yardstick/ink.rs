//! How close text and shapes are to what their outlines say, on whole and on broken scales.
//!
//! The truth is worked out here from the outlines, exactly: how much of each pixel they cover.
//! Nothing of it comes from the toolkit. The numbers are differences in percent of full ink, over
//! the pixels that have ink in either picture.
//!
//! Text may lie where the toolkit wants it, down to a hundredth of a pixel, for a line that is moved
//! as a whole is as good as before. Letters that are moved against each other count. `grey` says how
//! much of the ink lies on pixels that are neither full nor empty, and `(true)` how much it is in
//! truth: less is crisper, at the price of being further from the outline.

use std::path::Path;

use studio_ui::egui::StrokeKind;
use studio_ui::egui::epaint::CubicBezierShape;
use studio_ui::harness::Harness;
use studio_ui::{Align2, Color32, FontId, Rect, Shape, Stroke, Theme, fonts, pos2, theme, vec2};
use text::font::{FontFace, OutlineCmd};
use text::raster::{RasterCmd, rasterize_coverage};
use text::shape::{ScriptTag, TextDirection, shape_run};

const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];
const WORDS: &str = "Transform  Position 12.75 m  AVATAR fillet, Wölkchen";

pub fn measure(folder: &Path) {
    std::fs::create_dir_all(folder).expect("a folder to write to");
    println!("text: difference from the outlines in percent, middle square");
    println!(
        "{:<22} {:>5} {:>8} {:>8} {:>8} {:>7} {:>7}",
        "", "scale", "on black", "on white", "at best", "grey", "(true)"
    );
    let samples: [(&str, FontId, &[u8]); 4] = [
        ("usual text", theme::body(), fonts::INTER_REGULAR),
        ("small text", theme::small(), fonts::INTER_REGULAR),
        ("heading", theme::heading(), fonts::INTER_SEMIBOLD),
        ("code", theme::mono(), fonts::JETBRAINS_MONO),
    ];
    for (name, font, data) in samples {
        let face = FontFace::from_bytes(data.to_vec(), 0).expect("the font");
        for scale in SCALES {
            words(name, &font, &face, scale, folder);
        }
    }
    println!("\nshapes: difference from the outlines in percent");
    println!("{:<22} {:>5} {:>8} {:>8}", "", "scale", "middle", "worst");
    for (name, shape) in shapes() {
        for scale in SCALES {
            one_shape(name, &shape, scale, folder);
        }
    }
}

/// A picture of white on black, or black on white, as ink from 0 to 1.
struct Ink {
    width: usize,
    height: usize,
    of: Vec<f32>,
}

impl Ink {
    fn drawn(
        size: [f32; 2],
        scale: f32,
        dark: bool,
        folder: Option<&Path>,
        shape: &Painted,
    ) -> Self {
        let shape = shape.clone();
        let theme = if dark { Theme::Dark } else { Theme::Light };
        let harness = Harness::with(size, scale, theme, (), move |ui, ()| {
            let [back, front] = match dark {
                true => [Color32::BLACK, Color32::WHITE],
                false => [Color32::WHITE, Color32::BLACK],
            };
            let all = ui.ctx().content_rect();
            ui.painter().rect_filled(all.expand(2.0), 0.0, back);
            shape(ui.painter(), front);
        });
        let image = harness.image();
        if let Some(file) = folder {
            std::fs::write(file, image.encode_png().expect("a picture")).expect("written");
        }
        let ink = |pixel: &Color32| {
            let value = f32::from(pixel.g()) / 255.0;
            if dark { value } else { 1.0 - value }
        };
        Self {
            width: image.width,
            height: image.height,
            of: image.pixels.iter().map(ink).collect(),
        }
    }

    fn exact(outline: &[RasterCmd], width: usize, height: usize) -> Self {
        let covered = rasterize_coverage(outline, width, height);
        Self {
            width,
            height,
            of: covered
                .iter()
                .map(|&value| f32::from(value) / 255.0)
                .collect(),
        }
    }

    /// Root of the middle square, and the largest, after `bend` on the drawn ink.
    fn difference(&self, truth: &Self, bend: impl Fn(f32) -> f32) -> [f32; 2] {
        assert_eq!([self.width, self.height], [truth.width, truth.height]);
        let mut sum = 0.0;
        let mut count = 0;
        let mut worst: f32 = 0.0;
        for (&ours, &truth) in self.of.iter().zip(&truth.of) {
            if ours > 0.004 || truth > 0.004 {
                let by = bend(ours) - truth;
                sum += by * by;
                worst = worst.max(by.abs());
                count += 1;
            }
        }
        [(sum / count.max(1) as f32).sqrt() * 100.0, worst * 100.0]
    }

    /// How much of the ink is on pixels that are only partly covered.
    fn grey(&self) -> f32 {
        let all: f32 = self.of.iter().sum();
        let grey: f32 = self
            .of
            .iter()
            .map(|&ink| 4.0 * ink * (1.0 - ink) * ink)
            .sum();
        grey / all.max(1e-6) * 100.0
    }
}

type Painted = std::rc::Rc<dyn Fn(&studio_ui::egui::Painter, Color32)>;

// --- text --------------------------------------------------------------------

fn moved(outline: &[RasterCmd], by: [f32; 2]) -> Vec<RasterCmd> {
    let [dx, dy] = by;
    let one = |command: &RasterCmd| match *command {
        RasterCmd::MoveTo(x, y) => RasterCmd::MoveTo(x + dx, y + dy),
        RasterCmd::LineTo(x, y) => RasterCmd::LineTo(x + dx, y + dy),
        RasterCmd::QuadTo(a, b, x, y) => RasterCmd::QuadTo(a + dx, b + dy, x + dx, y + dy),
        RasterCmd::CubicTo(a, b, c, d, x, y) => {
            RasterCmd::CubicTo(a + dx, b + dy, c + dx, d + dy, x + dx, y + dy)
        }
        RasterCmd::Close => RasterCmd::Close,
    };
    outline.iter().map(one).collect()
}

/// The outlines of the words with the start of the line at the origin, in pixels.
fn outline(face: &FontFace, size: f32) -> Vec<RasterCmd> {
    let shaped = shape_run(face, WORDS, ScriptTag::Latin, TextDirection::Ltr, &[]);
    let unit = size / f32::from(face.units_per_em());
    let mut out = Vec::new();
    let mut x = 0.0;
    for glyph in shaped.expect("shaped") {
        let (left, up) = (x + glyph.x_offset as f32, glyph.y_offset as f32);
        let at = |x: f32, y: f32| ((x + left) * unit, -(y + up) * unit);
        for command in face.outline_glyph(glyph.glyph_id).unwrap_or_default() {
            out.push(match command {
                OutlineCmd::MoveTo(x, y) => {
                    let (x, y) = at(x, y);
                    RasterCmd::MoveTo(x, y)
                }
                OutlineCmd::LineTo(x, y) => {
                    let (x, y) = at(x, y);
                    RasterCmd::LineTo(x, y)
                }
                OutlineCmd::QuadTo(a, b, x, y) => {
                    let ((a, b), (x, y)) = (at(a, b), at(x, y));
                    RasterCmd::QuadTo(a, b, x, y)
                }
                OutlineCmd::CubicTo(a, b, c, d, x, y) => {
                    let ((a, b), (c, d), (x, y)) = (at(a, b), at(c, d), at(x, y));
                    RasterCmd::CubicTo(a, b, c, d, x, y)
                }
                OutlineCmd::Close => RasterCmd::Close,
            });
        }
        x += glyph.x_advance as f32;
    }
    out
}

fn words(name: &str, font: &FontId, face: &FontFace, scale: f32, folder: &Path) {
    let place = font.clone();
    let painted: Painted = std::rc::Rc::new(move |painter, color| {
        painter.text(
            pos2(8.0, 6.0),
            Align2::LEFT_TOP,
            WORDS,
            place.clone(),
            color,
        );
    });
    let size = [430.0, 34.0];
    let file = |dark: bool| {
        let on = if dark { "black" } else { "white" };
        folder.join(format!("{} {scale} on {on}.png", name.replace(' ', "_")))
    };
    let on_black = Ink::drawn(size, scale, true, Some(&file(true)), &painted);
    let on_white = Ink::drawn(size, scale, false, Some(&file(false)), &painted);

    let outline = outline(face, font.size * scale);
    let (width, height) = (on_black.width, on_black.height);
    let truth_at = |by: [f32; 2]| Ink::exact(&moved(&outline, by), width, height);
    // Where the line lies best: first roughly, then finer and finer around that.
    let mut best = ([8.0 * scale, 6.0 * scale + font.size * scale], f32::MAX);
    let mut step = 1.0;
    let mut reach = 6;
    while step > 0.01 {
        let around = best.0;
        for down in -reach..=reach {
            for right in -2_i32..=2 {
                let by = [
                    around[0] + right as f32 * step,
                    around[1] + down as f32 * step,
                ];
                let [far, _] = on_black.difference(&truth_at(by), |ink| ink);
                if far < best.1 {
                    best = (by, far);
                }
            }
        }
        step /= 2.0;
        reach = 2;
    }
    let truth = truth_at(best.0);
    // Toolkits make thin letters on dark ground a little lighter or heavier on purpose. This is
    // what is left without that.
    let bent = |ink: &Ink| {
        let powers = (10..=40).map(|power| power as f32 / 20.0);
        let of = |power: f32| ink.difference(&truth, |ink| ink.powf(power))[0];
        powers.map(of).fold(f32::MAX, f32::min)
    };
    println!(
        "{name:<22} {scale:>5} {:>8.2} {:>8.2} {:>8.2} {:>7.1} {:>7.1}",
        on_black.difference(&truth, |ink| ink)[0],
        on_white.difference(&truth, |ink| ink)[0],
        bent(&on_black).min(bent(&on_white)),
        on_black.grey(),
        truth.grey(),
    );
}

// --- shapes ------------------------------------------------------------------

/// How the toolkit is asked for it, and its true outline at a scale.
struct Drawing {
    painted: Painted,
    outline: Box<dyn Fn(f32) -> Vec<RasterCmd>>,
}

fn polygon(points: &[[f32; 2]], scale: f32) -> Vec<RasterCmd> {
    let mut out = Vec::new();
    for (at, [x, y]) in points.iter().enumerate() {
        out.push(match at {
            0 => RasterCmd::MoveTo(x * scale, y * scale),
            _ => RasterCmd::LineTo(x * scale, y * scale),
        });
    }
    out.push(RasterCmd::Close);
    out
}

/// A rectangle whose corners are quarters of circles, as many short lines.
fn round(rect: Rect, radius: f32) -> Vec<[f32; 2]> {
    let inner = rect.shrink(radius);
    let corners = [
        inner.right_bottom(),
        inner.left_bottom(),
        inner.left_top(),
        inner.right_top(),
    ];
    let quarter = std::f32::consts::FRAC_PI_2;
    let arc = |(at, corner): (usize, studio_ui::Pos2)| {
        (0..=64).map(move |step| {
            let angle = (at as f32 + step as f32 / 64.0) * quarter;
            [
                corner.x + radius * angle.cos(),
                corner.y + radius * angle.sin(),
            ]
        })
    };
    corners.into_iter().enumerate().flat_map(arc).collect()
}

/// The room between two outlines.
fn ring(outer: &[[f32; 2]], inner: &[[f32; 2]], scale: f32) -> Vec<RasterCmd> {
    let mut out = polygon(outer, scale);
    let back: Vec<[f32; 2]> = inner.iter().rev().copied().collect();
    out.extend(polygon(&back, scale));
    out
}

fn line(from: [f32; 2], to: [f32; 2], width: f32) -> Drawing {
    let along = vec2(to[0] - from[0], to[1] - from[1]).normalized();
    let aside = along.rot90() * width / 2.0;
    let corner = |at: [f32; 2], side: f32| [at[0] + aside.x * side, at[1] + aside.y * side];
    let points = vec![
        corner(from, 1.0),
        corner(to, 1.0),
        corner(to, -1.0),
        corner(from, -1.0),
    ];
    Drawing {
        painted: std::rc::Rc::new(move |painter, color| {
            painter.line_segment([from.into(), to.into()], Stroke::new(width, color));
        }),
        outline: Box::new(move |scale| polygon(&points, scale)),
    }
}

fn shapes() -> Vec<(&'static str, Drawing)> {
    let circle = |center: [f32; 2], radius: f32| {
        round(
            Rect::from_center_size(center.into(), vec2(radius, radius) * 2.0),
            radius,
        )
    };
    let disc = |center: [f32; 2], radius: f32| Drawing {
        painted: std::rc::Rc::new(move |painter, color| {
            painter.circle_filled(center.into(), radius, color);
        }),
        outline: Box::new(move |scale| polygon(&circle(center, radius), scale)),
    };
    let hoop = |center: [f32; 2], radius: f32, width: f32| Drawing {
        painted: std::rc::Rc::new(move |painter, color| {
            painter.circle_stroke(center.into(), radius, Stroke::new(width, color));
        }),
        outline: Box::new(move |scale| {
            // The toolkit lays the stroke of a circle around the radius, not on it.
            ring(
                &circle(center, radius + width),
                &circle(center, radius),
                scale,
            )
        }),
    };
    // On whole pixels at every one of the scales.
    let place = Rect::from_min_max(pos2(12.0, 12.0), pos2(84.0, 52.0));
    let card = Drawing {
        painted: std::rc::Rc::new(move |painter, color| {
            painter.rect_filled(place, 6.0, color);
        }),
        outline: Box::new(move |scale| polygon(&round(place, 6.0), scale)),
    };
    let frame = Drawing {
        painted: std::rc::Rc::new(move |painter, color| {
            painter.rect_stroke(place, 6.0, Stroke::new(2.0, color), StrokeKind::Inside);
        }),
        outline: Box::new(move |scale| {
            ring(&round(place, 6.0), &round(place.shrink(2.0), 4.0), scale)
        }),
    };
    let corners = [[14.3, 11.2], [82.6, 27.9], [31.7, 54.1]];
    let triangle = Drawing {
        painted: std::rc::Rc::new(move |painter, color| {
            let points = corners.map(Into::into).to_vec();
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        }),
        outline: Box::new(move |scale| polygon(&corners, scale)),
    };
    let bend: [[f32; 2]; 4] = [[10.0, 50.0], [50.0, 50.0], [45.0, 12.0], [86.0, 12.0]];
    let curve = Drawing {
        painted: std::rc::Rc::new(move |painter, color| {
            let points = bend.map(Into::into);
            let stroke = Stroke::new(1.5, color);
            let shape =
                CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, stroke);
            painter.add(shape);
        }),
        outline: Box::new(move |scale| {
            let at = |t: f32| {
                let s = 1.0 - t;
                let weights = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
                let slopes = [-s * s, s * s - 2.0 * s * t, 2.0 * s * t - t * t, t * t];
                let sum = |of: [f32; 4], axis: usize| -> f32 {
                    bend.iter()
                        .zip(of)
                        .map(|(point, part)| point[axis] * part)
                        .sum()
                };
                let way = vec2(sum(slopes, 0), sum(slopes, 1)).normalized().rot90() * 0.75;
                (vec2(sum(weights, 0), sum(weights, 1)), way)
            };
            let steps = (0..=400).map(|step| at(step as f32 / 400.0));
            let there = steps.clone().map(|(at, way)| [at.x + way.x, at.y + way.y]);
            let back = steps.rev().map(|(at, way)| [at.x - way.x, at.y - way.y]);
            polygon(&there.chain(back).collect::<Vec<_>>(), scale)
        }),
    };
    vec![
        ("thin line, 3 degrees", line([8.0, 20.3], [88.0, 24.5], 1.0)),
        (
            "thin line, 17 degrees",
            line([8.0, 20.3], [88.0, 44.8], 1.0),
        ),
        (
            "thin line, 45 degrees",
            line([20.0, 8.0], [68.0, 56.0], 1.0),
        ),
        (
            "line of 2, 71 degrees",
            line([30.0, 6.0], [47.2, 56.0], 2.0),
        ),
        ("curve of 1.5", curve),
        ("disc of 3.5", disc([24.5, 24.5], 3.5)),
        ("disc of 8", disc([24.5, 24.5], 8.0)),
        ("disc of 28", disc([48.0, 32.0], 28.0)),
        ("ring of 8", hoop([24.5, 24.5], 8.0, 1.0)),
        ("ring of 24", hoop([48.0, 32.0], 24.0, 1.5)),
        ("rounded rectangle", card),
        ("rounded frame", frame),
        ("triangle", triangle),
    ]
}

fn one_shape(name: &str, shape: &Drawing, scale: f32, folder: &Path) {
    let file = folder.join(format!("{} {scale}.png", name.replace([' ', ','], "_")));
    let ours = Ink::drawn([96.0, 64.0], scale, true, Some(&file), &shape.painted);
    let truth = Ink::exact(&(shape.outline)(scale), ours.width, ours.height);
    let [middle, worst] = ours.difference(&truth, |ink| ink);
    println!("{name:<22} {scale:>5} {middle:>8.2} {worst:>8.2}");
}
