//! Brushes that shape and paint the ground, and the layers it is made of.

use game_editor::heights::{self, UNREAL};
use game_editor::level_edit::{Brush, EditError, Falloff, LevelEditor, Tool};
use game_editor::session::Session;
use live_link::level_document::{AssetKind, GroundLayer, MAX_GROUND_LAYERS, Terrain};
use studio_ui::controls::button::Button;
use studio_ui::controls::color::ColorSpec;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{AssetSpec, PropertyGrid, Rows};
use studio_ui::{Edit, Icon, ScrollArea, Ui};

use crate::Request;
use crate::growth::Growth;
use crate::inspector::{Files, Steps, asset_path, file_icon, file_row, tidy};

/// Side of new ground in metres, unless the level is larger.
const SIDE: f32 = 200.0;

const TOOLS: [&str; 13] = [
    "Raise",
    "Lower",
    "Smooth",
    "Flatten",
    "Bumps",
    "Rain",
    "Slide",
    "Paint",
    "Blend",
    "Clear Plants",
    "Grow Plants",
    "Cut Hole",
    "Fill Hole",
];
/// These and the next ones have nothing to set but their size.
const PLANTS: usize = 9;
/// The last ones are only for large ground.
const HOLES: usize = 11;

/// Kilometres along a side of large ground, and its tiles. One is 128 metres wide.
const LARGE: [(&str, usize); 4] = [("1 km", 8), ("2 km", 16), ("4 km", 32), ("8 km", 64)];

pub struct Ground {
    tool: usize,
    brush: Brush,
    /// Strength of each tool, in the units of its rate.
    rates: [f64; TOOLS.len()],
    /// Metres across for bumps.
    bump: f64,
    /// Steepest slope that stays when loose ground slides.
    steepest: f64,
    /// Share of the layer that paint goes to.
    amount: f64,
    layer: usize,
    /// Whether only the chosen plants are cleared.
    only: bool,
    /// Which of [`LARGE`] is made next.
    large: usize,
    /// Metres of black and white in pictures of heights.
    range: [f64; 2],
    /// A dialog for such a picture.
    wish: Option<Request>,
    /// Events of the sound banks that the level has, at a revision of it.
    events: (Option<u64>, Vec<String>),
    growth: Growth,
}

impl Default for Ground {
    fn default() -> Self {
        Self {
            tool: 0,
            brush: Brush::default(),
            rates: [
                4.0, 4.0, 4.0, 4.0, 2.0, 4.0, 4.0, 2.0, 4.0, 0.0, 0.0, 0.0, 0.0,
            ],
            bump: 6.0,
            steepest: 35f64.to_radians(),
            amount: 1.0,
            layer: 0,
            only: false,
            large: 1,
            range: UNREAL.map(tidy),
            wish: None,
            events: (None, Vec::new()),
            growth: Growth::default(),
        }
    }
}

impl Ground {
    /// The brush as the view needs it.
    pub fn brush(&self) -> (Brush, Tool) {
        let rate = self.rates[self.tool];
        let tool = match self.tool {
            0 => Tool::Raise { rate },
            1 => Tool::Raise { rate: -rate },
            2 => Tool::Smooth { rate },
            3 => Tool::Flatten { rate, height: None },
            4 => Tool::Noise {
                rate,
                size: self.bump,
            },
            5 => Tool::Rain { rate },
            6 => Tool::Slide {
                rate,
                angle: self.steepest,
            },
            7 => Tool::Paint {
                layer: self.layer,
                rate,
                amount: self.amount,
            },
            8 => Tool::Blend { rate },
            9 | 10 => Tool::Clear {
                plant: self.only.then_some(self.growth.chosen),
                grow: self.tool > PLANTS,
            },
            tool => Tool::Hole {
                open: tool == HOLES,
            },
        };
        (self.brush, tool)
    }

    /// Metres of black and white in pictures of heights.
    pub fn range(&self) -> heights::Range {
        self.range.map(|metres| metres as f32)
    }

    pub fn take_wish(&mut self) -> Option<Request> {
        self.wish.take()
    }

    /// Heights from other programs and for them. Returns whether black and white are to be the ends
    /// of the ground.
    fn height_rows(&mut self, rows: &mut Rows<'_, '_>, there: bool) -> bool {
        let mut fits = false;
        let metres = NumberSpec::length().range(-16_000.0, 16_000.0);
        for (index, name) in ["Black", "White"].into_iter().enumerate() {
            let mut now = [self.range[index]];
            let usual = Some(tidy(UNREAL[index]));
            if rows.number(name, &mut now, metres, usual).any() {
                self.range[index] = now[0];
            }
        }
        rows.row("", None, |ui, _, _| {
            ui.horizontal(|ui| {
                if ui.add(Button::new("Import Heights…")).clicked() {
                    self.wish = Some(Request::HeightsFrom);
                }
                if !there {
                    return;
                }
                if ui.add(Button::new("Export…")).clicked() {
                    self.wish = Some(Request::HeightsTo);
                }
                let fit = ui.add(Button::new("Fit"));
                let tip = "Black and white as low and high as the ground";
                fits = fit.on_hover_text(tip).clicked();
            });
        });
        fits
    }

    /// Returns whether the brush was changed here, which picks it up.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        session: &mut Session,
        steps: &mut Steps,
        files: &Files,
    ) -> Result<bool, EditError> {
        let Some(ground) = &session.editor.level().terrain else {
            ui.label("This level has no ground yet.");
            let create_it = Button::new("Create Ground").icon(Icon::Plus);
            if ui.add(create_it).clicked() {
                create(&mut session.editor)?;
            }
            let mut make = false;
            PropertyGrid::new("Large Ground").show(ui, |rows| {
                rows.section("Large Ground", |rows| {
                    let mut size = [self.large];
                    let names = LARGE.map(|(name, _)| name);
                    if rows.choice("Side", &mut size, &names, None).any() {
                        self.large = size[0];
                    }
                    rows.row("", None, |ui, _, _| {
                        let button = Button::new("Create Large Ground").icon(Icon::Plus);
                        make = ui.add(button).clicked();
                    });
                });
                rows.section("Heights", |rows| {
                    self.height_rows(rows, false);
                });
            });
            if make {
                session.create_land(LARGE[self.large].1)?;
            }
            return Ok(false);
        };
        let layers = ground.layers.clone();
        let tools = if ground.file.is_some() {
            &TOOLS[..]
        } else {
            &TOOLS[..HOLES]
        };
        self.tool = self.tool.min(tools.len() - 1);
        self.layer = self.layer.min(layers.len().saturating_sub(1));
        let mut used = false;
        let mut fits = false;
        let mut done = Ok(());
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            PropertyGrid::new("Ground").show(ui, |rows| {
                rows.section("Brush", |rows| used = self.brush_rows(rows, tools));
                rows.section("Layers", |rows| {
                    done = self.layer_rows(rows, session, steps, files, &layers);
                });
                rows.section("Plants", |rows| {
                    let ground = (&layers[..], self.layer);
                    let grown = self.growth.rows(rows, session, steps, files, ground);
                    done = std::mem::replace(&mut done, Ok(())).and(grown);
                });
                rows.section("Heights", |rows| fits = self.height_rows(rows, true));
            });
        });
        let ground = session.editor.level().terrain.as_ref();
        if fits && let Some([low, high]) = ground.and_then(heights::span) {
            // Flat ground needs some room as well.
            self.range = [low, high.max(low + 1.0)].map(tidy);
        }
        done.map(|()| used)
    }

    fn brush_rows(&mut self, rows: &mut Rows<'_, '_>, tools: &[&str]) -> bool {
        let mut used = false;
        let mut tool = [self.tool];
        used |= rows.choice("Tool", &mut tool, tools, None).any();
        self.tool = tool[0];
        let radius = NumberSpec::length().range(0.25, 100.0);
        let mut now = [self.brush.radius];
        used |= rows.slider("Radius", &mut now, radius, None).any();
        self.brush.radius = now[0];
        if (PLANTS..HOLES).contains(&self.tool) {
            let mut only = [self.only];
            used |= rows.toggle("Only the chosen", &mut only, Some(false)).any();
            self.only = only[0];
        }
        if self.tool >= PLANTS {
            return used;
        }
        let mut slide = |name: &str, value: &mut f64, spec: NumberSpec| {
            let mut now = [*value];
            used |= rows.slider(name, &mut now, spec, None).any();
            *value = now[0];
        };
        let part = NumberSpec::percent();
        slide("Hard middle", &mut self.brush.hardness, part);
        let strength = NumberSpec::default().range(0.1, 20.0);
        slide("Strength", &mut self.rates[self.tool], strength);
        match TOOLS[self.tool] {
            "Bumps" => {
                let size = NumberSpec::length().range(0.5, 100.0);
                slide("Bump size", &mut self.bump, size);
            }
            "Slide" => {
                let angle = NumberSpec::angle().range(0.0, 89f64.to_radians());
                slide("Steepest", &mut self.steepest, angle);
            }
            "Paint" => slide("Amount", &mut self.amount, part),
            _ => {}
        }
        let edges = [
            Falloff::Smooth,
            Falloff::Linear,
            Falloff::Dome,
            Falloff::Peak,
        ];
        let now = edges.iter().position(|edge| *edge == self.brush.falloff);
        let mut edge = [now.unwrap_or(0)];
        let names = ["Smooth", "Straight", "Dome", "Peak"];
        used |= rows.choice("Edge", &mut edge, &names, None).any();
        self.brush.falloff = edges[edge[0]];
        used
    }

    fn layer_rows(
        &mut self,
        rows: &mut Rows<'_, '_>,
        session: &mut Session,
        steps: &mut Steps,
        files: &Files,
        layers: &[GroundLayer],
    ) -> Result<(), EditError> {
        let mut new = false;
        if layers.len() < MAX_GROUND_LAYERS {
            rows.row("New", None, |ui, _, _| {
                let add = Button::new("Add Layer").icon(Icon::Plus);
                new = ui.add(add).clicked();
            });
        }
        if new {
            let taken = |name: &String| layers.iter().any(|layer| layer.name == *name);
            let free = (layers.len() + 1..)
                .map(|n| format!("Layer{n}"))
                .find(|name| !taken(name));
            let layer = GroundLayer::new(free.unwrap_or_default());
            self.layer = session.editor.add_ground_layer(layer)?;
            return Ok(());
        }
        let Some(layer) = layers.get(self.layer) else {
            return Ok(());
        };
        let names: Vec<&str> = layers.iter().map(|layer| layer.name.as_str()).collect();
        let mut chosen = [self.layer];
        let edit = rows.choice("Layer", &mut chosen, &names, None);
        let index = self.layer;
        self.layer = chosen[0];
        if edit.any() {
            return Ok(());
        }

        let mut name = [layer.name.clone()];
        let edit = rows.whole_text("Name", &mut name);
        steps.apply(session, edit, |session, token| {
            session.editor.edit_live("Rename Layer", token, |tx| {
                if let Some(ground) = tx.terrain() {
                    ground.rename_layer(index, name[0].trim());
                }
                Ok(())
            })
        });
        let mut change = |edit: Edit, label: &str, to: &dyn Fn(&mut GroundLayer)| {
            steps.apply(session, edit, |session, token| {
                session.editor.edit_live(label, token, |tx| {
                    let ground = tx.terrain().as_mut();
                    if let Some(layer) = ground.and_then(|g| g.layers.get_mut(index)) {
                        to(layer);
                    }
                    Ok(())
                })
            });
        };
        let [r, g, b] = layer.color;
        let mut color = [[r, g, b, 1.0]];
        let plain = ColorSpec {
            alpha: false,
            hdr: false,
        };
        let edit = rows.color("Color", &mut color, plain, None);
        change(edit, "Layer Color", &|layer| {
            let [[r, g, b, _]] = color;
            layer.color = [r, g, b];
        });
        let mut tile = [tidy(layer.tile)];
        let wide = NumberSpec::length().range(0.01, 1000.0);
        let edit = rows.number("Picture width", &mut tile, wide, Some(4.0));
        change(edit, "Layer Size", &|layer| layer.tile = tile[0] as f32);
        let mut rough = [tidy(layer.roughness)];
        let edit = rows.slider("Roughness", &mut rough, NumberSpec::percent(), Some(0.9));
        change(edit, "Layer Roughness", &|layer| {
            layer.roughness = rough[0] as f32;
        });
        let mut friction = [tidy(layer.friction)];
        let plain = NumberSpec::default().range(0.0, 10.0);
        let edit = rows.number("Friction", &mut friction, plain, Some(0.5));
        change(edit, "Layer Friction", &|layer| {
            layer.friction = friction[0] as f32;
        });
        let mut bounce = [tidy(layer.bounce)];
        let edit = rows.slider("Bounce", &mut bounce, NumberSpec::percent(), Some(0.0));
        change(edit, "Layer Bounce", &|layer| {
            layer.bounce = bounce[0] as f32;
        });
        // Without a number of its own it follows the friction.
        let by_friction = tidy(layer.friction / GroundLayer::FRICTION);
        let mut grip = [tidy(layer.tyre_grip())];
        let edit = rows.number("Tyre grip", &mut grip, plain, Some(by_friction));
        change(edit, "Layer Grip", &|layer| {
            layer.grip = (grip[0] != by_friction).then_some(grip[0] as f32);
        });

        for (label, normal) in [("Picture", false), ("Bump map", true)] {
            let asset = if normal {
                &layer.normal
            } else {
                &layer.texture
            };
            let level = session.editor.level();
            let mut path = [asset.as_ref().map(|name| asset_path(level, name))];
            let edit = file_row(rows, label, AssetKind::Texture, files, &mut path);
            steps.apply(session, edit, |session, token| {
                let name = match &path[0] {
                    Some(path) => Some(session.use_file(path, label, token)?),
                    None => None,
                };
                session.editor.edit_live(label, token, |tx| {
                    let ground = tx.terrain().as_mut();
                    if let Some(layer) = ground.and_then(|g| g.layers.get_mut(index)) {
                        *(if normal {
                            &mut layer.normal
                        } else {
                            &mut layer.texture
                        }) = name;
                    }
                    Ok(())
                })
            });
        }
        let now = layer.material.as_ref();
        let mut path = [now.map(|name| asset_path(session.editor.level(), name))];
        let edit = file_row(rows, "Material", AssetKind::Material, files, &mut path);
        steps.apply(session, edit, |session, token| {
            let name = match &path[0] {
                Some(path) => Some(session.use_file(path, "Material", token)?),
                None => None,
            };
            session.editor.edit_live("Layer Material", token, |tx| {
                let ground = tx.terrain().as_mut();
                if let Some(layer) = ground.and_then(|g| g.layers.get_mut(index)) {
                    layer.material = name;
                }
                Ok(())
            })
        });
        self.touch_rows(rows, session, steps, files, layer)?;
        let mut gone = false;
        rows.row("", None, |ui, _, _| {
            let remove = Button::new("Remove Layer").icon(Icon::Trash);
            gone = ui.add(remove).clicked();
        });
        if gone {
            session.editor.remove_ground_layer(index)?;
        }
        Ok(())
    }
}

type Slot = fn(&mut GroundLayer) -> &mut Option<String>;

impl Ground {
    /// What a layer sounds like and what flies up from it. A sound can also be an event of a bank
    /// that the level has.
    fn touch_rows(
        &mut self,
        rows: &mut Rows<'_, '_>,
        session: &mut Session,
        steps: &mut Steps,
        files: &Files,
        layer: &GroundLayer,
    ) -> Result<(), EditError> {
        let revision = Some(session.editor.revision());
        if self.events.0 != revision {
            self.events = (revision, session.level_events());
        }
        let index = self.layer;
        let slots: [(&str, AssetKind, Slot); 3] = [
            ("Step sound", AssetKind::Sound, |layer| &mut layer.step),
            ("Hit sound", AssetKind::Sound, |layer| &mut layer.hit),
            ("Dust", AssetKind::Effect, |layer| &mut layer.dust),
        ];
        for (label, kind, slot) in slots {
            let now = slot(&mut layer.clone()).take();
            let mut path = [now.map(|name| asset_path(session.editor.level(), &name))];
            let sounds = files.get(&kind).into_iter().flatten();
            let events = self.events.1.iter().filter(|_| kind == AssetKind::Sound);
            let available: Vec<&str> = events.chain(sounds).map(String::as_str).collect();
            let spec = AssetSpec {
                kind: kind.as_str(),
                icon: file_icon(kind),
                available: &available,
            };
            let edit = rows.asset(label, &mut path, spec);
            let events = &self.events.1;
            steps.apply(session, edit, |session, token| {
                let name = match &path[0] {
                    Some(event) if events.contains(event) => Some(event.clone()),
                    Some(path) => Some(session.use_file(path, label, token)?),
                    None => None,
                };
                session.editor.edit_live(label, token, |tx| {
                    let ground = tx.terrain().as_mut();
                    if let Some(layer) = ground.and_then(|g| g.layers.get_mut(index)) {
                        *slot(layer) = name;
                    }
                    Ok(())
                })
            });
        }
        Ok(())
    }
}

/// Flat ground as wide as the level, or at least as wide as [`SIDE`].
pub fn create(editor: &mut LevelEditor) -> Result<(), EditError> {
    editor.edit("Create Ground", |tx| {
        let [x, _, z] = tx.level().world.size;
        let ground = tx.terrain();
        if ground.is_none() {
            *ground = Some(Terrain::flat(x.max(z).max(SIDE)));
        }
        Ok(())
    })
}
