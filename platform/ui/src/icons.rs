//! Studio's icons, drawn as lines and shapes.
//!
//! They are drawn in code on a 16 by 16 grid and fitted to whole pixels, so
//! they stay sharp at every screen scale, take any colour, and can never turn
//! into an empty box because a font lacks a character.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use egui::epaint::{CircleShape, Mesh, PathShape, PathStroke, RectShape, Tessellator};
use egui::{
    Color32, Context, Id, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui,
    Vec2, pos2, vec2,
};

use crate::theme::size;

macro_rules! icons {
    ($($name:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($name),+ }

        impl Icon {
            pub const ALL: &'static [Self] = &[$(Self::$name),+];

            pub fn name(self) -> &'static str {
                match self { $(Self::$name => stringify!($name)),+ }
            }
        }
    };
}

icons! {
    ChevronRight, ChevronDown, ChevronUp, ChevronLeft,
    Close, Check, Minus, Plus, Search, More, Grip,
    Visible, Hidden, Locked, Unlocked,
    Folder, File, Image, Object, Mesh, Light, Camera, Material, Sound, Script,
    Undo, Redo, Reset, Save, Settings, Trash, Copy, Link,
    Play, Pause, Stop, StepBack, StepForward, SkipBack, SkipForward, Record,
    Select, Move, Rotate, Scale, Keyframe, Curve,
    Info, Warning, Error, Success,
    SortUp, SortDown, Dock, Grid,
    Flag, Zone, Sparks, Letter, Wheel, Tree,
}

/// Maps the 16 by 16 grid onto the screen.
struct Pen<'a> {
    add: &'a mut dyn FnMut(Shape),
    origin: Pos2,
    unit: f32,
    pixel: f32,
    /// Line width in points: a whole number of pixels.
    width: f32,
    /// Half a pixel when lines are an odd number of pixels wide.
    offset: f32,
    color: Color32,
}

impl Pen<'_> {
    fn add(&mut self, shape: impl Into<Shape>) {
        (self.add)(shape.into());
    }

    /// Straight lines land on whole pixels.
    fn at(&self, x: f32, y: f32) -> Pos2 {
        // Many are right between two pixels. A little more has them go the same way everywhere.
        let snap = |origin: f32, v: f32| {
            ((origin + v * self.unit) / self.pixel + 1e-3).round() * self.pixel + self.offset
        };
        pos2(snap(self.origin.x, x), snap(self.origin.y, y))
    }

    /// Curves are left where they are.
    fn exact(&self, x: f32, y: f32) -> Pos2 {
        self.origin + vec2(x, y) * self.unit + Vec2::splat(self.offset)
    }

    fn stroke(&self) -> Stroke {
        Stroke::new(self.width, self.color)
    }

    fn line(&mut self, points: &[(f32, f32)]) {
        let points = points.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.add(PathShape::line(points, self.stroke()));
    }

    fn closed(&mut self, points: &[(f32, f32)]) {
        let points = points.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.add(PathShape::closed_line(points, self.stroke()));
    }

    fn filled(&mut self, points: &[(f32, f32)]) {
        let points = points.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.add(Shape::Path(PathShape {
            points,
            closed: true,
            fill: self.color,
            stroke: PathStroke::NONE,
        }));
    }

    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32) {
        let rect = Rect::from_min_max(self.at(x, y), self.at(x + w, y + h));
        let (radius, stroke) = (radius * self.unit, self.stroke());
        self.add(RectShape::stroke(rect, radius, stroke, StrokeKind::Middle));
    }

    fn rect_filled(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32) {
        let half = Vec2::splat(self.offset);
        let rect = Rect::from_min_max(self.at(x, y) - half, self.at(x + w, y + h) - half);
        self.add(RectShape::filled(rect, radius * self.unit, self.color));
    }

    fn circle(&mut self, x: f32, y: f32, r: f32) {
        self.add(CircleShape::stroke(
            self.at(x, y),
            r * self.unit,
            self.stroke(),
        ));
    }

    fn dot(&mut self, x: f32, y: f32, r: f32) {
        self.add(CircleShape::filled(
            self.at(x, y),
            r * self.unit,
            self.color,
        ));
    }

    /// Part of a circle, in degrees clockwise from the right.
    fn arc(&mut self, x: f32, y: f32, r: f32, from: f32, to: f32) {
        let points = (0..=24)
            .map(|i| {
                let a = (from + (to - from) * i as f32 / 24.0).to_radians();
                self.exact(x + r * a.cos(), y + r * a.sin())
            })
            .collect();
        self.add(PathShape::line(points, self.stroke()));
    }

    fn curve(&mut self, points: [(f32, f32); 4]) {
        let points = (0..=24)
            .map(|i| {
                let t = i as f32 / 24.0;
                let u = 1.0 - t;
                let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
                let sum = |f: fn(&(f32, f32)) -> f32| {
                    points.iter().zip(w).map(|(p, w)| f(p) * w).sum::<f32>()
                };
                self.exact(sum(|p| p.0), sum(|p| p.1))
            })
            .collect();
        self.add(PathShape::line(points, self.stroke()));
    }
}

/// The triangles of the icons on the screen, by all that they depend on. Most stay where they are
/// for many frames, and lines are slow to turn into triangles.
#[derive(Default)]
struct Drawn {
    /// Each with the pass that last painted it.
    all: HashMap<(Icon, [u32; 5], Color32), (Look, u64)>,
    /// The pass in which those that are gone from the screen were last thrown away.
    tidied: u64,
}

enum Look {
    /// It came in this pass. In a list that scrolls, all are elsewhere in the next.
    New,
    Kept(Arc<Mesh>),
    /// It has a disc. Small ones are in the texture of the letters, where they can move.
    HasDisc,
}

impl Icon {
    /// Draws the icon centred in `rect`, at the size of its shorter side.
    pub fn paint(self, painter: &Painter, rect: Rect, color: Color32) {
        if !painter.is_visible() || !painter.clip_rect().intersects(rect.expand(1.0)) {
            return;
        }
        let ctx = painter.ctx();
        let scale = painter.pixels_per_point();
        let sides = [rect.min.x, rect.min.y, rect.max.x, rect.max.y, scale];
        let key = (self, sides.map(f32::to_bits), color);
        let drawn = ctx.data_mut(|data| {
            let all: &mut Arc<Mutex<Drawn>> = data.get_temp_mut_or_default(Id::NULL);
            all.clone()
        });
        let Ok(mut drawn) = drawn.lock() else {
            return;
        };
        let now = ctx.cumulative_pass_nr();
        if drawn.tidied != now && !drawn.all.contains_key(&key) {
            drawn.tidied = now;
            // A frame can be two passes.
            drawn.all.retain(|_, (_, used)| *used + 2 >= now);
        }
        let (look, used) = drawn.all.entry(key).or_insert((Look::New, now));
        if matches!(look, Look::New) && *used != now {
            *look = self.look(ctx, scale, rect, color);
        }
        *used = now;
        if let Look::Kept(mesh) = look {
            painter.add(Shape::Mesh(mesh.clone()));
            return;
        }
        self.shapes(scale, rect, color, &mut |shape| {
            painter.add(shape);
        });
    }

    fn look(self, ctx: &Context, scale: f32, rect: Rect, color: Color32) -> Look {
        let options = ctx.tessellation_options(|options| *options);
        let mut tessellator = Tessellator::new(scale, options, [1, 1], Vec::new());
        let (mut mesh, mut has_disc) = (Mesh::default(), false);
        self.shapes(scale, rect, color, &mut |shape| {
            has_disc |= matches!(&shape, Shape::Circle(c) if c.fill != Color32::TRANSPARENT);
            tessellator.tessellate_shape(shape, &mut mesh);
        });
        match has_disc {
            true => Look::HasDisc,
            false => Look::Kept(Arc::new(mesh)),
        }
    }

    /// The shapes that [`Self::paint`] paints, for a window with `scale` pixels per point.
    pub fn shapes(self, scale: f32, rect: Rect, color: Color32, add: &mut dyn FnMut(Shape)) {
        let pixel = 1.0 / scale;
        // Without the last bits, which depend on where the rectangle is. They would decide how wide
        // the lines of an icon are.
        let side = (rect.width().min(rect.height()) * 64.0).round() / 64.0;
        let min = rect.center() - Vec2::splat(side / 2.0);
        let origin = pos2(
            (min.x * scale).round() * pixel,
            (min.y * scale).round() * pixel,
        );
        let unit = side / 16.0;
        let pixels = (1.25 * unit * scale).round().max(1.0);
        let mut pen = Pen {
            add,
            origin,
            unit,
            pixel,
            width: pixels * pixel,
            offset: if pixels % 2.0 == 1.0 {
                pixel / 2.0
            } else {
                0.0
            },
            color,
        };
        self.draw(&mut pen);
    }

    fn draw(self, p: &mut Pen<'_>) {
        match self {
            Self::ChevronRight => p.line(&[(6.0, 4.0), (10.0, 8.0), (6.0, 12.0)]),
            Self::ChevronDown => p.line(&[(4.0, 6.0), (8.0, 10.0), (12.0, 6.0)]),
            Self::ChevronUp => p.line(&[(4.0, 10.0), (8.0, 6.0), (12.0, 10.0)]),
            Self::ChevronLeft => p.line(&[(10.0, 4.0), (6.0, 8.0), (10.0, 12.0)]),
            Self::Close => {
                p.line(&[(4.0, 4.0), (12.0, 12.0)]);
                p.line(&[(12.0, 4.0), (4.0, 12.0)]);
            }
            Self::Check => p.line(&[(3.0, 8.0), (6.0, 11.0), (12.0, 5.0)]),
            Self::Minus => p.line(&[(3.0, 8.0), (13.0, 8.0)]),
            Self::Plus => {
                p.line(&[(3.0, 8.0), (13.0, 8.0)]);
                p.line(&[(8.0, 3.0), (8.0, 13.0)]);
            }
            Self::Search => {
                p.circle(7.0, 7.0, 4.0);
                p.line(&[(10.0, 10.0), (13.0, 13.0)]);
            }
            Self::More => {
                for x in [4.0, 8.0, 12.0] {
                    p.dot(x, 8.0, 1.1);
                }
            }
            Self::Grip => {
                for y in [4.0, 8.0, 12.0] {
                    p.dot(6.0, y, 0.9);
                    p.dot(10.0, y, 0.9);
                }
            }
            Self::Visible => {
                Self::eye(p);
                p.dot(8.0, 8.0, 1.9);
            }
            Self::Hidden => {
                Self::eye(p);
                p.line(&[(3.0, 13.0), (13.0, 3.0)]);
            }
            Self::Locked => {
                p.rect_filled(4.0, 7.0, 8.0, 6.0, 1.0);
                p.line(&[
                    (5.0, 7.0),
                    (5.0, 4.0),
                    (6.0, 3.0),
                    (10.0, 3.0),
                    (11.0, 4.0),
                    (11.0, 7.0),
                ]);
            }
            Self::Unlocked => {
                p.rect(4.0, 7.0, 8.0, 6.0, 1.0);
                p.line(&[(5.0, 7.0), (5.0, 4.0), (6.0, 3.0), (10.0, 3.0), (11.0, 4.0)]);
            }
            Self::Folder => p.closed(&[
                (2.0, 13.0),
                (2.0, 3.0),
                (6.0, 3.0),
                (8.0, 5.0),
                (14.0, 5.0),
                (14.0, 13.0),
            ]),
            Self::File => {
                p.closed(&[
                    (4.0, 14.0),
                    (4.0, 2.0),
                    (9.0, 2.0),
                    (12.0, 5.0),
                    (12.0, 14.0),
                ]);
                p.line(&[(9.0, 2.0), (9.0, 5.0), (12.0, 5.0)]);
            }
            Self::Image => {
                p.rect(2.0, 3.0, 12.0, 10.0, 1.0);
                p.dot(5.5, 6.5, 1.1);
                p.line(&[
                    (3.0, 12.0),
                    (7.0, 8.0),
                    (9.0, 10.0),
                    (11.0, 8.0),
                    (13.0, 10.0),
                ]);
            }
            Self::Object => {
                p.closed(&[
                    (8.0, 2.0),
                    (13.0, 5.0),
                    (13.0, 11.0),
                    (8.0, 14.0),
                    (3.0, 11.0),
                    (3.0, 5.0),
                ]);
                p.line(&[(3.0, 5.0), (8.0, 8.0), (13.0, 5.0)]);
                p.line(&[(8.0, 8.0), (8.0, 14.0)]);
            }
            Self::Mesh => {
                p.closed(&[(8.0, 2.0), (14.0, 13.0), (2.0, 13.0)]);
                p.closed(&[(5.0, 8.0), (11.0, 8.0), (8.0, 13.0)]);
            }
            Self::Light => {
                p.circle(8.0, 8.0, 2.6);
                for i in 0..8 {
                    // Without the last bits of a sine, which are not the same at every place.
                    let part = |of: f32| (of * 1e4).round() / 1e4;
                    let (s, c) = (i as f32 * 45.0).to_radians().sin_cos();
                    let (s, c) = (part(s), part(c));
                    let ends = [
                        p.exact(8.0 + 4.6 * c, 8.0 + 4.6 * s),
                        p.exact(8.0 + 6.4 * c, 8.0 + 6.4 * s),
                    ];
                    p.add(Shape::line_segment(ends, p.stroke()));
                }
            }
            Self::Camera => {
                p.rect(2.0, 5.0, 8.0, 7.0, 1.0);
                p.closed(&[(10.0, 8.0), (14.0, 5.0), (14.0, 12.0), (10.0, 9.0)]);
            }
            Self::Material => {
                p.circle(8.0, 8.0, 5.6);
                p.arc(8.0, 8.0, 3.2, 180.0, 270.0);
            }
            Self::Wheel => {
                p.circle(8.0, 8.0, 5.8);
                p.circle(8.0, 8.0, 2.4);
                p.dot(8.0, 8.0, 0.9);
            }
            Self::Sound => {
                p.filled(&[
                    (2.0, 6.0),
                    (5.0, 6.0),
                    (8.0, 3.0),
                    (8.0, 13.0),
                    (5.0, 10.0),
                    (2.0, 10.0),
                ]);
                p.arc(8.0, 8.0, 2.8, -50.0, 50.0);
                p.arc(8.0, 8.0, 5.4, -50.0, 50.0);
            }
            Self::Script => {
                p.line(&[(5.0, 4.0), (2.0, 8.0), (5.0, 12.0)]);
                p.line(&[(11.0, 4.0), (14.0, 8.0), (11.0, 12.0)]);
                p.line(&[(9.0, 3.0), (7.0, 13.0)]);
            }
            Self::Undo => {
                p.arc(8.0, 9.0, 4.6, -150.0, 90.0);
                p.line(&[(4.0, 3.0), (4.0, 7.0), (8.0, 7.0)]);
            }
            Self::Redo => {
                p.arc(8.0, 9.0, 4.6, -30.0, -270.0);
                p.line(&[(12.0, 3.0), (12.0, 7.0), (8.0, 7.0)]);
            }
            Self::Reset => {
                p.arc(8.0, 8.0, 5.0, -150.0, 150.0);
                p.line(&[(3.0, 2.0), (3.0, 6.0), (7.0, 6.0)]);
            }
            Self::Save => {
                p.line(&[(8.0, 2.0), (8.0, 10.0)]);
                p.line(&[(5.0, 7.0), (8.0, 10.0), (11.0, 7.0)]);
                p.line(&[(2.0, 10.0), (2.0, 13.0), (14.0, 13.0), (14.0, 10.0)]);
            }
            Self::Settings => {
                for (y, x) in [(4.0, 10.0), (8.0, 5.0), (12.0, 9.0)] {
                    p.line(&[(2.0, y), (x - 2.0, y)]);
                    p.line(&[(x + 2.0, y), (14.0, y)]);
                    p.circle(x, y, 1.7);
                }
            }
            Self::Trash => {
                p.line(&[(3.0, 4.0), (13.0, 4.0)]);
                p.line(&[(6.0, 4.0), (6.0, 2.0), (10.0, 2.0), (10.0, 4.0)]);
                p.line(&[(4.0, 4.0), (5.0, 14.0), (11.0, 14.0), (12.0, 4.0)]);
                p.line(&[(8.0, 7.0), (8.0, 11.0)]);
            }
            Self::Copy => {
                p.rect(5.0, 5.0, 9.0, 9.0, 1.0);
                p.line(&[
                    (11.0, 5.0),
                    (11.0, 2.0),
                    (2.0, 2.0),
                    (2.0, 11.0),
                    (5.0, 11.0),
                ]);
            }
            Self::Link => {
                p.line(&[
                    (7.0, 5.0),
                    (4.0, 5.0),
                    (2.0, 7.0),
                    (2.0, 9.0),
                    (4.0, 11.0),
                    (7.0, 11.0),
                ]);
                p.line(&[
                    (9.0, 5.0),
                    (12.0, 5.0),
                    (14.0, 7.0),
                    (14.0, 9.0),
                    (12.0, 11.0),
                    (9.0, 11.0),
                ]);
                p.line(&[(5.0, 8.0), (11.0, 8.0)]);
            }
            Self::Play => p.filled(&[(4.0, 2.0), (13.0, 8.0), (4.0, 14.0)]),
            Self::Pause => {
                p.rect_filled(4.0, 3.0, 3.0, 10.0, 0.0);
                p.rect_filled(9.0, 3.0, 3.0, 10.0, 0.0);
            }
            Self::Stop => p.rect_filled(4.0, 4.0, 8.0, 8.0, 0.0),
            Self::StepBack => {
                p.rect_filled(11.0, 3.0, 2.0, 10.0, 0.0);
                p.filled(&[(9.0, 3.0), (3.0, 8.0), (9.0, 13.0)]);
            }
            Self::StepForward => {
                p.rect_filled(3.0, 3.0, 2.0, 10.0, 0.0);
                p.filled(&[(7.0, 3.0), (13.0, 8.0), (7.0, 13.0)]);
            }
            Self::SkipBack => {
                p.rect_filled(3.0, 3.0, 2.0, 10.0, 0.0);
                p.filled(&[(13.0, 3.0), (6.0, 8.0), (13.0, 13.0)]);
            }
            Self::SkipForward => {
                p.rect_filled(11.0, 3.0, 2.0, 10.0, 0.0);
                p.filled(&[(3.0, 3.0), (10.0, 8.0), (3.0, 13.0)]);
            }
            Self::Flag => {
                p.line(&[(4.0, 14.0), (4.0, 2.0)]);
                p.filled(&[(4.0, 2.0), (13.0, 5.0), (4.0, 9.0)]);
            }
            Self::Zone => {
                for (x, dx) in [(2.0, 1.0), (14.0, -1.0)] {
                    for (y, dy) in [(2.0, 1.0), (14.0, -1.0)] {
                        p.line(&[(x + 4.0 * dx, y), (x, y), (x, y + 4.0 * dy)]);
                    }
                }
            }
            Self::Tree => {
                // One thing, and what it is made of.
                p.line(&[(8.0, 5.0), (8.0, 8.0)]);
                p.line(&[(3.5, 11.0), (3.5, 8.0), (12.5, 8.0), (12.5, 11.0)]);
                for (x, y) in [(8.0, 3.5), (3.5, 12.0), (12.5, 12.0)] {
                    p.dot(x, y, 1.8);
                }
            }
            Self::Letter => {
                p.line(&[(3.5, 13.0), (8.0, 3.0), (12.5, 13.0)]);
                p.line(&[(5.3, 9.0), (10.7, 9.0)]);
            }
            Self::Sparks => {
                // One large and one small star with four points.
                for (x, y, long) in [(6.5, 9.5, 4.0), (11.5, 4.5, 2.0)] {
                    let short = long * 0.36;
                    let points = [
                        (x, y - long),
                        (x + short, y - short),
                        (x + long, y),
                        (x + short, y + short),
                        (x, y + long),
                        (x - short, y + short),
                        (x - long, y),
                        (x - short, y - short),
                    ];
                    p.closed(&points);
                }
            }
            Self::Record => p.dot(8.0, 8.0, 5.0),
            Self::Select => p.closed(&[
                (4.0, 2.0),
                (13.0, 9.0),
                (9.0, 9.0),
                (11.0, 14.0),
                (9.0, 14.0),
                (7.0, 10.0),
                (4.0, 12.0),
            ]),
            Self::Move => {
                p.line(&[(8.0, 2.0), (8.0, 14.0)]);
                p.line(&[(2.0, 8.0), (14.0, 8.0)]);
                p.line(&[(6.0, 4.0), (8.0, 2.0), (10.0, 4.0)]);
                p.line(&[(6.0, 12.0), (8.0, 14.0), (10.0, 12.0)]);
                p.line(&[(4.0, 6.0), (2.0, 8.0), (4.0, 10.0)]);
                p.line(&[(12.0, 6.0), (14.0, 8.0), (12.0, 10.0)]);
            }
            Self::Rotate => {
                p.arc(8.0, 8.0, 5.2, -60.0, 220.0);
                p.line(&[(7.0, 1.0), (11.0, 3.0), (8.0, 6.0)]);
            }
            Self::Scale => {
                p.rect(2.0, 9.0, 5.0, 5.0, 0.0);
                p.line(&[(7.0, 9.0), (14.0, 2.0)]);
                p.line(&[(10.0, 2.0), (14.0, 2.0), (14.0, 6.0)]);
            }
            Self::Keyframe => {
                p.filled(&[(8.0, 3.0), (13.0, 8.0), (8.0, 13.0), (3.0, 8.0)]);
            }
            Self::Curve => {
                p.curve([(2.0, 13.0), (9.0, 13.0), (7.0, 3.0), (14.0, 3.0)]);
            }
            Self::Info => {
                p.circle(8.0, 8.0, 5.8);
                p.line(&[(8.0, 7.0), (8.0, 11.0)]);
                p.dot(8.0, 5.0, 0.9);
            }
            Self::Warning => {
                p.closed(&[(8.0, 2.0), (14.0, 13.0), (2.0, 13.0)]);
                p.line(&[(8.0, 6.0), (8.0, 9.0)]);
                p.dot(8.0, 11.0, 0.9);
            }
            Self::Error => {
                p.circle(8.0, 8.0, 5.8);
                p.line(&[(6.0, 6.0), (10.0, 10.0)]);
                p.line(&[(10.0, 6.0), (6.0, 10.0)]);
            }
            Self::Success => {
                p.circle(8.0, 8.0, 5.8);
                p.line(&[(5.0, 8.0), (7.0, 10.0), (11.0, 6.0)]);
            }
            Self::SortUp => p.filled(&[(8.0, 5.0), (12.0, 10.0), (4.0, 10.0)]),
            Self::SortDown => p.filled(&[(4.0, 6.0), (12.0, 6.0), (8.0, 11.0)]),
            Self::Dock => {
                p.rect(2.0, 3.0, 12.0, 10.0, 1.0);
                p.line(&[(6.0, 3.0), (6.0, 13.0)]);
                p.line(&[(6.0, 9.0), (14.0, 9.0)]);
            }
            Self::Grid => {
                p.rect(2.0, 2.0, 12.0, 12.0, 0.0);
                p.line(&[(8.0, 2.0), (8.0, 14.0)]);
                p.line(&[(2.0, 8.0), (14.0, 8.0)]);
            }
        }
    }

    fn eye(p: &mut Pen<'_>) {
        p.curve([(1.5, 8.0), (5.0, 3.0), (11.0, 3.0), (14.5, 8.0)]);
        p.curve([(1.5, 8.0), (5.0, 13.0), (11.0, 13.0), (14.5, 8.0)]);
    }

    /// Adds the icon to a layout. It is decoration: whatever it means has to be
    /// said by the name of the control it belongs to.
    pub fn show(self, ui: &mut Ui, color: Color32) -> Response {
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(size::ICON), Sense::hover());
        if ui.is_rect_visible(rect) {
            self.paint(ui.painter(), rect, color);
        }
        response
    }
}
