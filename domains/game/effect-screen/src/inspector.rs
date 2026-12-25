//! The properties of an effect or of one of its emitters.

use asset_db::catalog::{relative_uri, resolve_uri};
use live_link::level_document::AssetKind;
use studio_ui::controls::button::Button;
use studio_ui::controls::color::ColorSpec;
use studio_ui::controls::gradient::Gradient as GradientBar;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::points::{Axis, Points};
use studio_ui::controls::property::{AssetSpec, PropertyGrid, Rows};
use studio_ui::egui::Popup;
use studio_ui::units::Unit;
use studio_ui::{Edit, Icon, Palette, RichText, ScrollArea, Ui};
use vfx::{
    After, Blend, Burst, Curve, EffectDef, EmitterDef, Facing, Frames, Gradient, Hits, Lamp, Look,
    MAX_PARTICLES, Shape, Span, Swirl, Trail, Turbulence, When,
};

use crate::document::Document;
use crate::{Chosen, rename};

/// Points that a curve or a gradient can have.
const POINTS: usize = 64;

/// What rows need to show and change parts of the effect.
pub struct Work<'a> {
    pub document: &'a mut Document,
    pub chosen: &'a mut Chosen,
    /// Paths of the textures in the project.
    pub pictures: &'a [String],
}

fn plain(low: f64, high: f64) -> NumberSpec {
    NumberSpec::default().range(low, high).decimals(0, 3)
}

fn metres(low: f64, high: f64) -> NumberSpec {
    plain(low, high).unit(Unit::LENGTH)
}

fn seconds(low: f64) -> NumberSpec {
    plain(low, 3600.0).unit(Unit::TIME)
}

fn speed(low: f64) -> NumberSpec {
    plain(low, 1e4).unit(Unit::SPEED)
}

fn pull() -> NumberSpec {
    plain(-1e3, 1e3).unit(Unit::ACCELERATION)
}

fn degrees(most: f64) -> NumberSpec {
    plain(-most, most).unit(Unit::DEGREES).speed(0.5)
}

/// Mostly 0 to 1, but more or less is allowed.
fn share(low: f64, high: f64) -> NumberSpec {
    NumberSpec::percent().range(low, high)
}

fn note(rows: &mut Rows<'_, '_>, text: &str) {
    let ui = rows.ui();
    let weak = Palette::of(ui).text_weak;
    ui.label(RichText::new(text).color(weak));
}

fn add(rows: &mut Rows<'_, '_>, name: &str) -> bool {
    let button = Button::new(name).icon(Icon::Plus);
    rows.ui().add(button).clicked()
}

/// Points of a curve in the order a file needs: each after the one before.
fn apart<T>(points: &mut [(f32, T)]) {
    const STEP: f32 = 0.001;
    for i in 1..points.len() {
        points[i].0 = points[i].0.max(points[i - 1].0 + STEP);
    }
    if let Some(last) = points.last_mut() {
        last.0 = last.0.min(1.0);
    }
    for i in (1..points.len()).rev() {
        points[i - 1].0 = points[i - 1].0.min(points[i].0 - STEP);
    }
}

pub fn show(ui: &mut Ui, work: &mut Work<'_>) {
    let chosen = work.chosen.clone();
    let effect = work.document.now().clone();
    ScrollArea::vertical()
        .id_salt("effect properties")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            PropertyGrid::new("Properties").show(ui, |rows| match &chosen {
                Chosen::Effect => {
                    rows.section("Effect", |rows| {
                        let now = f64::from(effect.warm_up);
                        let spec = seconds(0.0).range(0.0, 30.0);
                        let set = |effect: &mut EffectDef, to| effect.warm_up = to as f32;
                        work.document
                            .number(rows, "Warm-up", spec, Some(0.0), now, set);
                    });
                    note(rows, "Smoke that has been rising before anybody came.");
                }
                Chosen::Emitter(name) => {
                    if let Some(emitter) = effect.emitters.iter().find(|e| e.name == *name) {
                        let mut one = One {
                            work,
                            usual: EmitterDef::new(""),
                            effect: &effect,
                            now: emitter,
                        };
                        one.show(rows);
                    }
                }
            });
        });
}

/// The rows of one emitter.
struct One<'w, 'a> {
    work: &'w mut Work<'a>,
    usual: EmitterDef,
    effect: &'w EffectDef,
    now: &'w EmitterDef,
}

type Get<T> = fn(&mut EmitterDef) -> Option<&mut T>;

impl One<'_, '_> {
    /// Turns what a control reports into a step that changes this emitter.
    fn apply(&mut self, label: &str, edit: Edit, change: impl FnOnce(&mut EmitterDef)) {
        let name = &self.now.name;
        self.work.document.apply(label, edit, |effect| {
            if let Some(emitter) = effect.emitters.iter_mut().find(|e| e.name == *name) {
                change(emitter);
            }
            Ok(())
        });
    }

    fn edit(&mut self, label: &str, change: impl FnOnce(&mut EmitterDef)) {
        self.apply(label, Edit::INSTANT, change);
    }

    /// The value in the emitter as it is now, and in a new one.
    fn read<T: Clone>(&mut self, get: Get<T>) -> Option<(T, Option<T>)> {
        let now = get(&mut self.now.clone())?.clone();
        Some((now, get(&mut self.usual).cloned()))
    }

    fn number(&mut self, rows: &mut Rows<'_, '_>, title: &str, spec: NumberSpec, get: Get<f32>) {
        let Some((now, usual)) = self.read(get) else {
            return;
        };
        let mut values = [f64::from(now)];
        let edit = rows.number(title, &mut values, spec, usual.map(f64::from));
        self.apply(title, edit, |emitter| {
            if let Some(value) = get(emitter) {
                *value = values[0] as f32;
            }
        });
    }

    fn span(&mut self, rows: &mut Rows<'_, '_>, title: &str, spec: NumberSpec, get: Get<Span>) {
        let Some((now, usual)) = self.read(get) else {
            return;
        };
        let pair = |span: Span| [f64::from(span.0), f64::from(span.1)];
        let mut values = [pair(now)];
        let edit = rows.between(title, &mut values, spec, usual.map(pair));
        self.apply(title, edit, |emitter| {
            if let Some(value) = get(emitter) {
                *value = Span(values[0][0] as f32, values[0][1] as f32);
            }
        });
    }

    fn toggle(&mut self, rows: &mut Rows<'_, '_>, title: &str, get: Get<bool>) {
        let Some((now, usual)) = self.read(get) else {
            return;
        };
        let mut values = [now];
        let edit = rows.toggle(title, &mut values, usual);
        self.apply(title, edit, |emitter| {
            if let Some(value) = get(emitter) {
                *value = values[0];
            }
        });
    }

    /// One of several. `now` is the place of what is there.
    fn choice(
        &mut self,
        rows: &mut Rows<'_, '_>,
        title: &str,
        options: &[&str],
        now: usize,
        set: impl FnOnce(&mut EmitterDef, usize),
    ) {
        let mut values = [now];
        let edit = rows.choice(title, &mut values, options, None);
        self.apply(title, edit, |emitter| set(emitter, values[0]));
    }

    /// A curve over a life or a round. Shows more above 1 when it is needed.
    fn curve(&mut self, rows: &mut Rows<'_, '_>, title: &str, across: &str, get: Get<Curve>) {
        let Some((now, _)) = self.read(get) else {
            return;
        };
        rows.section(title, |rows| {
            let mut points: Vec<[f64; 2]> = (now.0.iter())
                .map(|&(x, y)| [f64::from(x), f64::from(y)])
                .collect();
            let across = Axis::new(across, share(0.0, 1.0));
            let up = Axis::new("Times", plain(0.0, 1e3)).fits(1.0);
            let shown = Points::new(title, across, up).most(POINTS).height(96.0);
            let done = shown.show(rows.ui(), &mut points);
            let mut points: Vec<_> = (points.iter())
                .map(|&[x, y]| (x as f32, y as f32))
                .collect();
            apart(&mut points);
            self.apply(title, done.edit, |emitter| {
                if let Some(curve) = get(emitter) {
                    *curve = Curve(points);
                }
            });
        });
    }

    fn gradient(&mut self, rows: &mut Rows<'_, '_>, title: &str, get: Get<Gradient>) {
        let Some((now, _)) = self.read(get) else {
            return;
        };
        rows.section(title, |rows| {
            let mut stops = now.0;
            let bar = GradientBar::new(title, COLOR).most(POINTS);
            let done = bar.show(rows.ui(), &mut stops);
            apart(&mut stops);
            self.apply(title, done.edit, |emitter| {
                if let Some(gradient) = get(emitter) {
                    *gradient = Gradient(stops);
                }
            });
        });
    }

    fn show(&mut self, rows: &mut Rows<'_, '_>) {
        rows.section("Emitter", |rows| self.name(rows));
        rows.section("Appears", |rows| self.appears(rows));
        if self.now.after.is_none() {
            rows.section("Bursts", |rows| self.bursts(rows));
            if self.now.rate > 0.0 {
                self.curve(rows, "Rate over duration", "Duration", |e| {
                    Some(&mut e.rate_over)
                });
            }
        }
        rows.section("Shape", |rows| self.shape(rows));
        rows.section("Motion", |rows| self.way(rows));
        self.extras(rows);
        rows.section("Size", |rows| {
            self.span(rows, "Size", metres(0.0, 1e3), |e| Some(&mut e.size));
            self.number(rows, "Height", share(0.001, 1e3), |e| Some(&mut e.aspect));
            self.span(rows, "Angle", degrees(3600.0), |e| Some(&mut e.angle));
            let spec = degrees(3.6e4).unit(TURNS);
            self.span(rows, "Spin", spec, |e| Some(&mut e.spin));
        });
        self.curve(rows, "Size over life", "Life", |e| Some(&mut e.size_over));
        rows.section("Colour", |rows| self.colors(rows));
        self.gradient(rows, "Colour over life", |e| Some(&mut e.color_over));
        rows.section("Look", |rows| {
            self.look(rows, false, |e| Some(&mut e.look));
        });
        self.trail(rows);
        self.lamp(rows);
        self.add_part(rows);
    }

    fn name(&mut self, rows: &mut Rows<'_, '_>) {
        let from = &self.now.name;
        let mut names = [from.clone()];
        let edit = rows.whole_text("Name", &mut names);
        if edit.committed {
            let to = names[0].trim();
            let done = (self.work.document).edit("Rename", |effect| rename(effect, from, to));
            if done {
                *self.work.chosen = Chosen::Emitter(to.to_owned());
            }
        }
    }

    fn appears(&mut self, rows: &mut Rows<'_, '_>) {
        // By itself, or where particles of another emitter end or hit something.
        let mut starts: Vec<(String, Option<(String, When)>)> = vec![("By Itself".into(), None)];
        for other in self
            .effect
            .emitters
            .iter()
            .filter(|e| e.name != self.now.name)
        {
            let name = &other.name;
            let mut start = |words: String, when| starts.push((words, Some((name.clone(), when))));
            start(format!("Where {name} Ends"), When::Ended);
            if other.hits.is_some() {
                start(format!("Where {name} Hits"), When::Hit);
            }
        }
        let after = self.now.after.as_ref();
        let now = after.map(|after| (after.emitter.clone(), after.when));
        let at = starts.iter().position(|(_, start)| *start == now);
        let options: Vec<&str> = starts.iter().map(|(name, _)| name.as_str()).collect();
        self.choice(rows, "Begins", &options, at.unwrap_or(0), |emitter, to| {
            let old = emitter.after.take();
            emitter.after = starts[to].1.clone().map(|(name, when)| After {
                emitter: name,
                when,
                count: old.as_ref().map_or(Span::just(1.0), |old| old.count),
                inherit: old.map_or(0.0, |old| old.inherit),
            });
        });
        if self.now.after.is_some() {
            self.span(rows, "Each time", plain(0.0, 1e3), |e| {
                Some(&mut e.after.as_mut()?.count)
            });
            self.number(rows, "Keeps velocity", share(-10.0, 10.0), |e| {
                Some(&mut e.after.as_mut()?.inherit)
            });
        } else {
            let each_second = plain(0.0, 1e6).speed(0.2);
            self.number(rows, "Per second", each_second, |e| Some(&mut e.rate));
            let each_metre = plain(0.0, 1e4).speed(0.1);
            self.number(rows, "Per metre", each_metre, |e| Some(&mut e.per_metre));
            self.number(rows, "Delay", seconds(0.0), |e| Some(&mut e.delay));
            self.number(rows, "Duration", seconds(0.01), |e| Some(&mut e.seconds));
            self.toggle(rows, "Repeats", |e| Some(&mut e.looping));
        }
        let mut values = [f64::from(self.now.most)];
        let spec = NumberSpec::whole().range(1.0, f64::from(MAX_PARTICLES));
        let usual = f64::from(self.usual.most);
        let edit = rows.number("At most", &mut values, spec, Some(usual));
        self.apply("At most", edit, |e| e.most = values[0] as u32);
        self.span(rows, "Life", seconds(0.001), |e| Some(&mut e.life));
    }

    fn bursts(&mut self, rows: &mut Rows<'_, '_>) {
        let mut gone = None;
        for (index, burst) in self.now.bursts.iter().enumerate() {
            let title = format!("Burst {}", index + 1);
            let removed = rows.removable_section(&title, |rows| {
                let spec = seconds(0.0).range(0.0, f64::from(self.now.seconds));
                let mut at = [f64::from(burst.at)];
                let edit = rows.number("After", &mut at, spec, Some(0.0));
                self.apply("Time of a Burst", edit, |e| {
                    if let Some(burst) = e.bursts.get_mut(index) {
                        burst.at = at[0] as f32;
                    }
                });
                let mut count = [[burst.count.0, burst.count.1].map(f64::from)];
                let spec = NumberSpec::whole().range(0.0, f64::from(MAX_PARTICLES));
                let edit = rows.between("Particles", &mut count, spec, None);
                self.apply("Particles of a Burst", edit, |e| {
                    if let Some(burst) = e.bursts.get_mut(index) {
                        let [low, high] = count[0].map(|v| v as f32);
                        burst.count = Span(low, high);
                    }
                });
            });
            if removed {
                gone = Some(index);
            }
        }
        if let Some(index) = gone {
            self.edit("Remove Burst", |e| {
                e.bursts.remove(index);
            });
        }
        if add(rows, "Add Burst") {
            self.edit("Add Burst", |e| {
                e.bursts.push(Burst {
                    at: 0.0,
                    count: Span::just(20.0),
                });
            });
        }
    }

    fn shape(&mut self, rows: &mut Rows<'_, '_>) {
        let options = ["Cone", "Ball", "Box", "Ring"];
        let now = match self.now.shape {
            Shape::Cone { .. } => 0,
            Shape::Sphere { .. } => 1,
            Shape::Box { .. } => 2,
            Shape::Ring { .. } => 3,
        };
        self.choice(rows, "Form", &options, now, |e, to| {
            // About as large as before.
            let size = match e.shape {
                Shape::Cone { radius, .. }
                | Shape::Sphere { radius, .. }
                | Shape::Ring { radius, .. } => radius,
                Shape::Box { size } => size[0].max(size[2]) / 2.0,
            };
            e.shape = match to {
                0 => Shape::Cone {
                    angle: 15.0,
                    radius: size,
                },
                1 => Shape::Sphere {
                    radius: size,
                    shell: false,
                },
                2 => Shape::Box {
                    size: [size * 2.0; 3],
                },
                _ => Shape::Ring {
                    radius: size.max(0.1),
                    width: 0.0,
                },
            };
        });
        let far = metres(0.0, 1e4);
        self.number(rows, "Radius", far, |e| match &mut e.shape {
            Shape::Cone { radius, .. }
            | Shape::Sphere { radius, .. }
            | Shape::Ring { radius, .. } => Some(radius),
            Shape::Box { .. } => None,
        });
        match self.now.shape {
            Shape::Cone { .. } => {
                let spec = degrees(180.0).range(0.0, 180.0);
                self.number(rows, "Opening angle", spec, |e| match &mut e.shape {
                    Shape::Cone { angle, .. } => Some(angle),
                    _ => None,
                });
            }
            Shape::Sphere { .. } => self.toggle(rows, "Surface only", |e| match &mut e.shape {
                Shape::Sphere { shell, .. } => Some(shell),
                _ => None,
            }),
            Shape::Ring { .. } => self.number(rows, "Width", far, |e| match &mut e.shape {
                Shape::Ring { width, .. } => Some(width),
                _ => None,
            }),
            Shape::Box { size } => {
                let mut values = [size.map(f64::from)];
                let edit = rows.vector("Sides", &mut values, far, None);
                self.apply("Sides", edit, |e| {
                    e.shape = Shape::Box {
                        size: values[0].map(|v| v as f32),
                    };
                });
            }
        }
        self.toggle(rows, "Attached", |e| Some(&mut e.local));
    }

    fn way(&mut self, rows: &mut Rows<'_, '_>) {
        self.span(rows, "Speed", speed(-1e4), |e| Some(&mut e.speed));
        self.span(rows, "Sideways", speed(-1e4), |e| Some(&mut e.velocity[0]));
        self.span(rows, "Upwards", speed(-1e4), |e| Some(&mut e.velocity[1]));
        self.span(rows, "Forwards", speed(-1e4), |e| Some(&mut e.velocity[2]));
        self.number(rows, "Keeps velocity", share(-10.0, 10.0), |e| {
            Some(&mut e.inherit)
        });
        self.number(rows, "Gravity", share(-100.0, 100.0), |e| {
            Some(&mut e.gravity)
        });
        self.number(rows, "Drag", plain(0.0, 1e3), |e| Some(&mut e.drag));
        self.number(rows, "Wind", share(-10.0, 10.0), |e| Some(&mut e.wind));
    }

    /// What an emitter may have besides: turbulence, a swirl and hits.
    fn extras(&mut self, rows: &mut Rows<'_, '_>) {
        if self.now.turbulence.is_some()
            && rows.removable_section("Turbulence", |rows| {
                self.number(rows, "Turbulence speed", speed(0.0).range(0.0, 1e3), |e| {
                    Some(&mut e.turbulence.as_mut()?.speed)
                });
                self.number(rows, "Swirl size", metres(0.01, 1e3), |e| {
                    Some(&mut e.turbulence.as_mut()?.size)
                });
                self.number(rows, "Drift", speed(-1e3).range(-1e3, 1e3), |e| {
                    Some(&mut e.turbulence.as_mut()?.drift)
                });
            })
        {
            self.edit("Remove Turbulence", |e| e.turbulence = None);
        }
        if self.now.swirl.is_some()
            && rows.removable_section("Swirl", |rows| {
                self.number(rows, "Around", pull(), |e| {
                    Some(&mut e.swirl.as_mut()?.around)
                });
                self.number(rows, "Inwards", pull(), |e| {
                    Some(&mut e.swirl.as_mut()?.inwards)
                });
            })
        {
            self.edit("Remove Swirl", |e| e.swirl = None);
        }
        if self.now.hits.is_some()
            && rows.removable_section("Collisions", |rows| {
                let part = share(0.0, 1.0);
                self.number(rows, "Bounce", part, |e| Some(&mut e.hits.as_mut()?.bounce));
                self.number(rows, "Friction", part, |e| {
                    Some(&mut e.hits.as_mut()?.friction)
                });
                self.number(rows, "Life lost", part, |e| {
                    Some(&mut e.hits.as_mut()?.wear)
                });
                self.number(rows, "Touch radius", share(0.0, 10.0), |e| {
                    Some(&mut e.hits.as_mut()?.radius)
                });
            })
        {
            self.edit("Remove Collisions", |e| e.hits = None);
        }
    }

    fn colors(&mut self, rows: &mut Rows<'_, '_>) {
        for (index, title) in ["From", "To"].into_iter().enumerate() {
            let mut values = [self.now.color[index]];
            let edit = rows.color(title, &mut values, COLOR, Some(self.usual.color[index]));
            self.apply("Colour", edit, |e| e.color[index] = values[0]);
        }
        let spec = plain(0.0, 1e5);
        self.number(rows, "Glow", spec, |e| Some(&mut e.glow));
    }

    fn look(&mut self, rows: &mut Rows<'_, '_>, ribbon: bool, get: Get<Look>) {
        let Some((now, _)) = self.read(get) else {
            return;
        };
        let look = |change: &dyn Fn(&mut Look), emitter: &mut EmitterDef| {
            if let Some(look) = get(emitter) {
                change(look);
            }
        };
        self.picture(rows, &now, get);
        if now.picture.is_some() && !ribbon {
            for (axis, title) in ["Columns", "Rows"].into_iter().enumerate() {
                let mut values = [f64::from(now.grid[axis])];
                let spec = NumberSpec::whole().range(1.0, 255.0);
                let edit = rows.number(title, &mut values, spec, Some(1.0));
                let set = |l: &mut Look| l.grid[axis] = values[0] as u8;
                self.apply(title, edit, |e| look(&set, e));
            }
        }
        if now.grid != [1, 1] && !ribbon {
            let options = ["Once in Its Life", "At a Rate", "One of Them"];
            let at = match now.frames {
                Frames::Life => 0,
                Frames::Rate(_) => 1,
                Frames::Any => 2,
            };
            self.choice(rows, "Shows images", &options, at, |e, to| {
                let frames = [Frames::Life, Frames::Rate(12.0), Frames::Any][to];
                look(&|l| l.frames = frames, e);
            });
            if let Frames::Rate(rate) = now.frames {
                let mut values = [f64::from(rate)];
                let spec = plain(0.0, 1e3).speed(0.1);
                let edit = rows.number("Images a second", &mut values, spec, None);
                let set = |l: &mut Look| l.frames = Frames::Rate(values[0] as f32);
                self.apply("Images a second", edit, |e| look(&set, e));
            }
        }
        let blends = [Blend::Alpha, Blend::Add, Blend::Premultiplied];
        let options = ["Transparent", "Additive", "Premultiplied"];
        let at = blends.iter().position(|blend| *blend == now.blend);
        self.choice(rows, "Blending", &options, at.unwrap_or(0), |e, to| {
            look(&|l| l.blend = blends[to], e);
        });
        if !ribbon {
            let options = ["The Camera", "The Camera, Upright", "Its Way", "Up, Flat"];
            let at = match now.facing {
                Facing::Camera => 0,
                Facing::Upright { .. } => 1,
                Facing::Velocity { .. } => 2,
                Facing::Flat => 3,
            };
            self.choice(rows, "Faces", &options, at, |e, to| {
                let facing = match to {
                    0 => Facing::Camera,
                    1 => Facing::Upright { foot: 0.5 },
                    2 => Facing::Velocity { stretch: 0.02 },
                    _ => Facing::Flat,
                };
                look(&|l| l.facing = facing, e);
            });
            if let Facing::Upright { foot } = now.facing {
                let mut values = [f64::from(foot)];
                let edit = rows.number("Below its place", &mut values, share(0.0, 1.0), Some(0.5));
                let foot = values[0] as f32;
                let set = |l: &mut Look| l.facing = Facing::Upright { foot };
                self.apply("Below its place", edit, |e| look(&set, e));
            }
            if let Facing::Velocity { stretch } = now.facing {
                let mut values = [f64::from(stretch)];
                let spec = plain(0.0, 100.0).unit(Unit::TIME).speed(0.001);
                let edit = rows.number("Stretches", &mut values, spec, None);
                let stretch = values[0] as f32;
                let set = |l: &mut Look| l.facing = Facing::Velocity { stretch };
                self.apply("Stretches", edit, |e| look(&set, e));
            }
        }
        let mut lit = [f64::from(now.lit)];
        let edit = rows.number("Lit", &mut lit, share(0.0, 1.0), Some(0.0));
        let set = |l: &mut Look| l.lit = lit[0] as f32;
        self.apply("Lit", edit, |e| look(&set, e));
        let mut soft = [f64::from(now.soft)];
        let edit = rows.number("Soft edge", &mut soft, metres(0.0, 100.0), Some(0.0));
        let set = |l: &mut Look| l.soft = soft[0] as f32;
        self.apply("Soft edge", edit, |e| look(&set, e));
    }

    /// The slot for the picture. The file says where it is from its own folder.
    fn picture(&mut self, rows: &mut Rows<'_, '_>, now: &Look, get: Get<Look>) {
        let path = self.work.document.path();
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let folder = folder.to_owned();
        let files: Vec<&str> = self.work.pictures.iter().map(String::as_str).collect();
        let spec = AssetSpec {
            kind: AssetKind::Texture.as_str(),
            icon: Icon::Image,
            available: &files,
        };
        let shown = (now.picture.as_ref()).map(|file| {
            // Something outside the project shows as it is written.
            resolve_uri(&folder, file).unwrap_or_else(|| file.clone())
        });
        let mut values = [shown];
        let edit = rows.asset("Picture", &mut values, spec);
        let [picture] = values;
        self.apply("Picture", edit, |emitter| {
            if let Some(look) = get(emitter) {
                look.picture = picture.map(|path| relative_uri(&folder, &path));
                if look.picture.is_none() {
                    look.grid = [1, 1];
                }
            }
        });
    }

    fn trail(&mut self, rows: &mut Rows<'_, '_>) {
        let Some(trail) = &self.now.trail else {
            return;
        };
        let gone = rows.removable_section("Trail", |rows| {
            self.number(rows, "Trail length", seconds(0.01).range(0.01, 60.0), |e| {
                Some(&mut e.trail.as_mut()?.seconds)
            });
            let mut values = [f64::from(trail.points)];
            let spec = NumberSpec::whole().range(2.0, 64.0);
            let edit = rows.number("Points", &mut values, spec, Some(16.0));
            self.apply("Points", edit, |e| {
                if let Some(trail) = &mut e.trail {
                    trail.points = values[0] as u8;
                }
            });
            self.toggle(rows, "Trail only", |e| Some(&mut e.trail.as_mut()?.alone));
            self.look(rows, true, |e| Some(&mut e.trail.as_mut()?.look));
        });
        self.curve(rows, "Width along the trail", "Way back", |e| {
            Some(&mut e.trail.as_mut()?.width_over)
        });
        self.gradient(rows, "Colour along the trail", |e| {
            Some(&mut e.trail.as_mut()?.color_over)
        });
        if gone {
            self.edit("Remove Trail", |e| e.trail = None);
        }
    }

    fn lamp(&mut self, rows: &mut Rows<'_, '_>) {
        let Some(lamp) = self.now.lamp else {
            return;
        };
        let gone = rows.removable_section("Light", |rows| {
            self.number(rows, "Strength", plain(0.0, 1e6), |e| {
                Some(&mut e.lamp.as_mut()?.intensity)
            });
            self.number(rows, "Range", metres(0.01, 1e3), |e| {
                Some(&mut e.lamp.as_mut()?.range)
            });
            let mut values = [f64::from(lamp.most)];
            let spec = NumberSpec::whole().range(0.0, 255.0);
            let edit = rows.number("Lamps", &mut values, spec, None);
            self.apply("Lamps", edit, |e| {
                if let Some(lamp) = &mut e.lamp {
                    lamp.most = values[0] as u8;
                }
            });
        });
        if gone {
            self.edit("Remove Light", |e| e.lamp = None);
        }
    }

    /// A menu of everything that the emitter does not have yet.
    fn add_part(&mut self, rows: &mut Rows<'_, '_>) {
        type Add = fn(&mut EmitterDef);
        let now = self.now;
        let parts: [(&str, bool, Add); 5] = [
            ("Turbulence", now.turbulence.is_some(), |e| {
                e.turbulence = Some(Turbulence {
                    speed: 1.0,
                    size: 0.5,
                    drift: 0.5,
                });
                // Without the air's hold it would do nothing.
                if e.drag == 0.0 {
                    e.drag = 1.0;
                }
            }),
            ("Swirl", now.swirl.is_some(), |e| {
                e.swirl = Some(Swirl {
                    around: 2.0,
                    inwards: 2.0,
                });
            }),
            ("Collisions", now.hits.is_some(), |e| {
                e.hits = Some(Hits {
                    bounce: 0.4,
                    friction: 0.2,
                    wear: 0.0,
                    radius: 0.5,
                });
            }),
            ("Trail", now.trail.is_some(), |e| {
                e.trail = Some(Trail {
                    seconds: 0.5,
                    points: 16,
                    width_over: Curve(vec![(0.0, 1.0), (1.0, 0.0)]),
                    color_over: Gradient(vec![(0.0, [1.0; 4]), (1.0, [1.0, 1.0, 1.0, 0.0])]),
                    look: Look {
                        blend: e.look.blend,
                        ..Look::default()
                    },
                    alone: false,
                });
            }),
            ("Light", now.lamp.is_some(), |e| {
                e.lamp = Some(Lamp {
                    intensity: 1.0,
                    range: 5.0,
                    most: 2,
                });
            }),
        ];
        if parts.iter().all(|(_, there, _)| *there) {
            return;
        }
        let button = rows
            .ui()
            .add(Button::new("Add to Emitter").icon(Icon::Plus));
        let mut wanted = None;
        Popup::menu(&button)
            .accessible_name("Add to Emitter")
            .show(|ui| {
                for (name, _, make) in parts.iter().filter(|(_, there, _)| !there) {
                    if ui.add(Button::new(name)).clicked() {
                        wanted = Some((name, make));
                        ui.close();
                    }
                }
            });
        if let Some((name, make)) = wanted {
            self.edit(&format!("Add {name}"), make);
        }
    }
}

const COLOR: ColorSpec = ColorSpec {
    alpha: true,
    hdr: true,
};

/// Degrees in a second.
const TURNS: Unit = Unit {
    shown: "°/s",
    ..Unit::DEGREES
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_of_a_curve_come_one_after_the_other() {
        let mut points = [(0.2, 0), (0.2, 1), (1.0, 2), (1.0, 3)];
        apart(&mut points);
        assert!(points.windows(2).all(|p| p[0].0 < p[1].0), "{points:?}");
        assert!(points[3].0 <= 1.0 && points[0].0 == 0.2);
    }
}
