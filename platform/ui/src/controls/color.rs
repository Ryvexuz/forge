//! Colours, stored the way light adds up and shown the way screens work.
//!
//! Values are **linear** RGB with separate alpha, as materials and lights need
//! them. The picker, the hex code and the 0 to 255 numbers show **sRGB**, as
//! every other program does. Converting happens here and nowhere else.
//! Values above 1 are allowed for lights and are shown as a colour and a
//! brightness in stops.

use egui::accesskit::{Action, Role};
use egui::epaint::Mesh;
use egui::{
    Color32, Id, Key, Modifiers, Popup, PopupCloseBehavior, Rect, Response, Sense, Shape, Stroke,
    StrokeKind, Ui, WidgetInfo, pos2, vec2,
};

use super::number::{NumberField, NumberSpec, same};
use super::text::TextField;
use super::{Edit, Outcome, elided, focus_ring, keep_keys, load, store, take_key, text_at};
use crate::theme::{Palette, RADIUS, body, mono, size, space};

/// Linear RGB and alpha.
pub type LinearRgba = [f32; 4];

/// What a colour field allows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorSpec {
    pub alpha: bool,
    /// Brighter than white, for lights and glowing materials.
    pub hdr: bool,
}

/// One linear channel as sRGB, both from 0 to 1.
pub fn to_srgb(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

/// One sRGB channel as linear, both from 0 to 1.
pub fn to_linear(srgb: f32) -> f32 {
    if srgb <= 0.040_45 {
        srgb / 12.92
    } else {
        ((srgb + 0.055) / 1.055).powf(2.4)
    }
}

/// The colour as the screen should show it, without alpha. Anything brighter
/// than white is scaled down so its hue stays.
pub fn to_screen(color: LinearRgba) -> Color32 {
    let brightest = color[0].max(color[1]).max(color[2]).max(1.0);
    let channel = |v: f32| (to_srgb((v / brightest).max(0.0)) * 255.0).round() as u8;
    Color32::from_rgb(channel(color[0]), channel(color[1]), channel(color[2]))
}

/// `#RRGGBB`, or `#RRGGBBAA` with alpha, in sRGB.
pub fn to_hex(color: LinearRgba, alpha: bool) -> String {
    let c = to_screen(color);
    let mut text = format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b());
    if alpha {
        text += &format!("{:02X}", (color[3].clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    text
}

/// Reads `#RGB`, `#RRGGBB` or `#RRGGBBAA`, with or without the `#`.
pub fn from_hex(text: &str) -> Option<LinearRgba> {
    let digits: Vec<f32> = text
        .trim()
        .trim_start_matches('#')
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as f32))
        .collect::<Option<_>>()?;
    let pair = |i: usize| (digits[i] * 16.0 + digits[i + 1]) / 255.0;
    let [r, g, b, a] = match digits.len() {
        3 => [digits[0] / 15.0, digits[1] / 15.0, digits[2] / 15.0, 1.0],
        6 => [pair(0), pair(2), pair(4), 1.0],
        8 => [pair(0), pair(2), pair(4), pair(6)],
        _ => return None,
    };
    Some([to_linear(r), to_linear(g), to_linear(b), a])
}

/// Hue, saturation and value of the sRGB colour, each from 0 to 1, with the
/// brightness beyond white in stops.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Hsv {
    h: f32,
    s: f32,
    v: f32,
    stops: f32,
}

impl Hsv {
    fn from_linear(color: LinearRgba) -> Self {
        let brightest = color[0].max(color[1]).max(color[2]);
        let stops = if brightest > 1.0 {
            brightest.log2()
        } else {
            0.0
        };
        let scale = stops.exp2();
        let [r, g, b] = [0, 1, 2].map(|i| to_srgb((color[i] / scale).clamp(0.0, 1.0)));
        let max = r.max(g).max(b);
        let range = max - r.min(g).min(b);
        let h = if range <= 0.0 {
            0.0
        } else if max == r {
            ((g - b) / range).rem_euclid(6.0) / 6.0
        } else if max == g {
            ((b - r) / range + 2.0) / 6.0
        } else {
            ((r - g) / range + 4.0) / 6.0
        };
        let s = if max > 0.0 { range / max } else { 0.0 };
        Self {
            h,
            s,
            v: max,
            stops,
        }
    }

    fn srgb(self) -> [f32; 3] {
        let channel = |n: f32| {
            let k = (n + self.h * 6.0).rem_euclid(6.0);
            self.v - self.v * self.s * k.min(4.0 - k).clamp(0.0, 1.0)
        };
        [channel(5.0), channel(3.0), channel(1.0)]
    }

    fn linear(self, alpha: f32) -> LinearRgba {
        let scale = self.stops.exp2();
        let [r, g, b] = self.srgb().map(|v| to_linear(v) * scale);
        [r, g, b, alpha]
    }

    fn screen(self) -> Color32 {
        let [r, g, b] = self.srgb().map(|v| (v * 255.0).round() as u8);
        Color32::from_rgb(r, g, b)
    }
}

/// Kept while the picker is open, because grey has no hue and black has no
/// saturation, and dragging through them must not lose either.
#[derive(Clone, Default)]
struct State {
    hsv: Option<(Hsv, LinearRgba)>,
    hex: String,
    hex_problem: bool,
    /// The colours from before a drag in the picker.
    start: Option<Vec<LinearRgba>>,
    stepping: bool,
}

/// Shows a colour as a swatch and its hex code. A click or Enter opens the
/// picker. Edits one or several colours.
pub fn color_field(
    ui: &mut Ui,
    name: &str,
    values: &mut [LinearRgba],
    spec: ColorSpec,
    width: f32,
) -> Outcome {
    let p = Palette::of(ui);
    let enabled = ui.is_enabled() && !values.is_empty();
    let (rect, response) = ui.allocate_exact_size(vec2(width, size::CONTROL), Sense::click());
    let popup = Popup::default_response_id(&response);
    let open = Popup::is_id_open(ui.ctx(), popup);
    let mixed = !same(values);
    let text = match values.first() {
        Some(_) if mixed => "Mixed".to_owned(),
        Some(&color) => describe(color, spec),
        None => String::new(),
    };
    response.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::ColorWell, enabled, name);
        info.current_text_value = Some(text.clone());
        info
    });
    if let Some(&color) = values.first() {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            let c = to_screen(color);
            node.set_color_value(egui::accesskit::Color {
                red: c.r(),
                green: c.g(),
                blue: c.b(),
                alpha: (color[3].clamp(0.0, 1.0) * 255.0) as u8,
            });
            node.set_expanded(open);
        });
    }

    if ui.is_rect_visible(rect) {
        let fill = if enabled { p.field } else { p.panel };
        let outline = if enabled && response.hovered() {
            p.control_border
        } else {
            p.border
        };
        ui.painter().rect(
            rect,
            RADIUS,
            fill,
            Stroke::new(1.0, outline),
            StrokeKind::Inside,
        );
        let swatch = Rect::from_min_size(rect.min + vec2(4.0, 4.0), vec2(28.0, 14.0));
        if mixed {
            let each = swatch.width() / values.len().min(4) as f32;
            for (index, &color) in values.iter().take(4).enumerate() {
                let left = swatch.left() + index as f32 * each;
                let part = Rect::from_min_size(pos2(left, swatch.top()), vec2(each, 14.0));
                paint_swatch(ui, part, color, spec);
            }
        } else if let Some(&color) = values.first() {
            paint_swatch(ui, swatch, color, spec);
        }
        ui.painter()
            .rect_stroke(swatch, 2.0, Stroke::new(1.0, p.border), StrokeKind::Outside);
        let ink = match (enabled, mixed) {
            (false, _) => p.text_disabled,
            (true, true) => p.text_weak,
            (true, false) => p.text,
        };
        let font = if mixed { body() } else { mono() };
        let galley = elided(
            ui.painter(),
            text,
            font,
            ink,
            rect.right() - swatch.right() - 14.0,
        );
        text_at(ui.painter(), swatch.right() + 8.0, rect.center().y, galley);
        if response.has_focus() {
            focus_ring(ui, rect);
        }
    }

    let mut edit = Edit::NONE;
    let id = response.id.with("picker");
    let mut state: State = load(ui, id);
    if enabled {
        let shown = Popup::menu(&response)
            .kind(egui::PopupKind::Popup)
            .gap(4.0)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .accessible_name(name)
            .show(|ui| edit |= picker(ui, id, &mut state, values, spec));
        if shown.is_none() {
            if state.start.take().is_some() {
                edit.committed = true;
            }
            state.hsv = None;
        }
    }
    store(ui, id, state);
    Outcome { response, edit }
}

fn describe(color: LinearRgba, spec: ColorSpec) -> String {
    let mut text = to_hex(color, false);
    let brightest = color[0].max(color[1]).max(color[2]);
    if spec.hdr && brightest > 1.0 {
        text += &format!(" +{:.1} EV", brightest.log2());
    }
    if spec.alpha && color[3] < 1.0 {
        text += &format!(" {:.0}%", color[3] * 100.0);
    }
    text
}

fn paint_swatch(ui: &Ui, rect: Rect, color: LinearRgba, spec: ColorSpec) {
    let solid = to_screen(color);
    if spec.alpha && color[3] < 1.0 {
        // Half of it solid, so the colour itself can be judged.
        let (left, right) = rect.split_left_right_at_fraction(0.5);
        ui.painter().rect_filled(left, 0.0, solid);
        checkerboard(ui, right);
        ui.painter()
            .rect_filled(right, 0.0, solid.gamma_multiply(color[3].clamp(0.0, 1.0)));
    } else {
        ui.painter().rect_filled(rect, 0.0, solid);
    }
}

pub(super) fn checkerboard(ui: &Ui, rect: Rect) {
    const SQUARE: f32 = 5.0;
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::from_gray(150));
    let columns = (rect.width() / SQUARE).ceil() as usize;
    let rows = (rect.height() / SQUARE).ceil() as usize;
    for row in 0..rows {
        for column in (row % 2..columns).step_by(2) {
            let at = rect.min + vec2(column as f32, row as f32) * SQUARE;
            painter.rect_filled(
                Rect::from_min_size(at, vec2(SQUARE, SQUARE)),
                0.0,
                Color32::from_gray(100),
            );
        }
    }
}

const PICKER: f32 = 232.0;

fn picker(
    ui: &mut Ui,
    id: Id,
    state: &mut State,
    values: &mut [LinearRgba],
    spec: ColorSpec,
) -> Edit {
    let mut edit = Edit::NONE;
    ui.set_width(PICKER);
    ui.spacing_mut().item_spacing.y = 8.0;
    let before = values[0];
    // Someone else may have changed the colour, for instance with undo.
    let mut hsv = match state.hsv {
        Some((hsv, color)) if color == before => hsv,
        _ => {
            state.hex = to_hex(before, spec.alpha);
            state.hex_problem = false;
            Hsv::from_linear(before)
        }
    };
    let mut alpha = before[3];

    let hue = Hsv {
        s: 1.0,
        v: 1.0,
        stops: 0.0,
        ..hsv
    }
    .screen();
    let mut dragging = Drag::default();
    let area = plane(ui, id.with("plane"), hsv, hue, &mut dragging);
    if let Some([s, v]) = area {
        hsv.s = s;
        hsv.v = v;
    }
    let hues: Vec<Color32> = (0..=12)
        .map(|i| {
            Hsv {
                h: i as f32 / 12.0,
                s: 1.0,
                v: 1.0,
                stops: 0.0,
            }
            .screen()
        })
        .collect();
    let strip_hue = strip(
        ui,
        id.with("hue"),
        "Hue",
        hsv.h,
        &hues,
        false,
        &mut dragging,
    );
    if let Some(h) = strip_hue {
        hsv.h = h;
    }
    let mut touched = area.is_some() || strip_hue.is_some();
    if spec.alpha {
        let solid = to_screen(before);
        let ramp = [solid.gamma_multiply(0.0), solid];
        if let Some(a) = strip(
            ui,
            id.with("alpha"),
            "Opacity",
            alpha,
            &ramp,
            true,
            &mut dragging,
        ) {
            alpha = a;
            touched = true;
        }
    }

    // Everything above is one change from press to release.
    if dragging.began && state.start.is_none() {
        state.start = Some(values.to_vec());
        edit.began = true;
    }
    if touched {
        let new = hsv.linear(alpha);
        if state.start.is_none() {
            // Arrow keys.
            state.start = Some(values.to_vec());
            state.stepping = true;
            edit.began = true;
        }
        edit.live = true;
        values.fill(new);
        state.hex = to_hex(new, spec.alpha);
        state.hex_problem = false;
    }
    if let Some(start) = &state.start {
        if !state.stepping && take_key(ui.ctx(), Modifiers::NONE, Key::Escape) > 0 {
            if start.len() == values.len() {
                values.copy_from_slice(start);
            }
            hsv = Hsv::from_linear(values[0]);
            state.hex = to_hex(values[0], spec.alpha);
            state.start = None;
            ui.stop_dragging();
            edit = Edit {
                cancelled: true,
                ..Edit::NONE
            };
        } else {
            let held = if state.stepping {
                ui.input(|input| {
                    [
                        Key::ArrowLeft,
                        Key::ArrowRight,
                        Key::ArrowUp,
                        Key::ArrowDown,
                    ]
                    .iter()
                    .any(|&key| input.key_down(key))
                })
            } else {
                ui.input(|input| input.pointer.primary_down())
            };
            if !held {
                state.start = None;
                state.stepping = false;
                edit.committed = true;
            }
        }
    }

    // Numbers, as sRGB from 0 to 255.
    let shown_before = values[0];
    let mut channels = Edit::NONE;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        let count = if spec.alpha { 4.0 } else { 3.0 };
        let width = ((PICKER - space::S * (count - 1.0)) / count).floor();
        let spec255 = NumberSpec::whole().range(0.0, 255.0).speed(0.5);
        for (index, (letter, long)) in [("R", "Red"), ("G", "Green"), ("B", "Blue")]
            .into_iter()
            .enumerate()
        {
            let scale = hsv.stops.exp2();
            let shown = to_srgb((shown_before[index] / scale).clamp(0.0, 1.0)) * 255.0;
            let mut number = [f64::from(shown.round())];
            let outcome = NumberField::new(long, spec255)
                .axis(letter, Palette::of(ui).axis[index])
                .width(width)
                .id(id.with(long))
                .show(ui, &mut number);
            if outcome.edit.value_changed() {
                for value in values.iter_mut() {
                    value[index] = to_linear(number[0] as f32 / 255.0) * scale;
                }
            }
            channels |= outcome.edit;
        }
        if spec.alpha {
            let mut number = [f64::from(shown_before[3])];
            let outcome = NumberField::new("Alpha", NumberSpec::percent().decimals(0, 0))
                .width(width)
                .id(id.with("alpha number"))
                .show(ui, &mut number);
            if outcome.edit.value_changed() {
                for value in values.iter_mut() {
                    value[3] = number[0] as f32;
                }
            }
            channels |= outcome.edit;
        }
    });
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        let problem = state
            .hex_problem
            .then_some("Write a colour as #RRGGBB, for example #FF8800.");
        let width = if spec.hdr { 104.0 } else { PICKER };
        let outcome = TextField::new("Hex code")
            .code()
            .width(width)
            .invalid(problem)
            .id(id.with("hex"))
            .show(ui, &mut state.hex);
        if outcome.edit.committed {
            match from_hex(&state.hex) {
                Some(color) => {
                    let scale = hsv.stops.exp2();
                    let digits = state.hex.trim().trim_start_matches('#').len();
                    for value in values.iter_mut() {
                        let a = if digits == 8 && spec.alpha {
                            color[3]
                        } else {
                            value[3]
                        };
                        *value = [color[0] * scale, color[1] * scale, color[2] * scale, a];
                    }
                    channels |= Edit::instant_if(values[0] != shown_before);
                }
                None => state.hex_problem = true,
            }
        } else if outcome.edit.live {
            state.hex_problem = false;
        }
        if spec.hdr {
            let mut stops = [f64::from(hsv.stops)];
            let outcome = NumberField::new(
                "Brightness",
                NumberSpec {
                    unit: crate::units::Unit {
                        shown: "EV",
                        scale: 1.0,
                        accepts: &[("EV", 1.0)],
                    },
                    ..NumberSpec::default()
                        .range(0.0, 20.0)
                        .speed(0.02)
                        .decimals(1, 2)
                },
            )
            .default_value(Some(0.0))
            .width(PICKER - 104.0 - space::S)
            .id(id.with("stops"))
            .show(ui, &mut stops);
            if outcome.edit.value_changed() {
                let factor = (stops[0] as f32).exp2() / hsv.stops.exp2();
                for value in values.iter_mut() {
                    for channel in &mut value[0..3] {
                        *channel *= factor;
                    }
                }
                hsv.stops = stops[0] as f32;
            }
            channels |= outcome.edit;
        }
    });
    if channels.value_changed() {
        let new = Hsv::from_linear(values[0]);
        // Keep what the new colour cannot say.
        hsv = Hsv {
            h: if new.s > 0.0 && new.v > 0.0 {
                new.h
            } else {
                hsv.h
            },
            s: if new.v > 0.0 { new.s } else { hsv.s },
            v: new.v,
            stops: if spec.hdr {
                new.stops.max(hsv.stops)
            } else {
                0.0
            },
        };
        if !state.hex_problem {
            state.hex = to_hex(values[0], spec.alpha);
        }
    }
    edit |= channels;
    state.hsv = Some((hsv, values[0]));
    edit
}

#[derive(Default)]
struct Drag {
    began: bool,
}

/// The square with saturation to the right and value upwards.
fn plane(ui: &mut Ui, id: Id, hsv: Hsv, hue: Color32, drag: &mut Drag) -> Option<[f32; 2]> {
    let (_, rect) = ui.allocate_space(vec2(PICKER, 150.0));
    let response = ui.interact(rect, id, Sense::click_and_drag());
    let mut new = pressed_at(ui, &response, drag)
        .map(|at| [at.x.clamp(0.0, 1.0), 1.0 - at.y.clamp(0.0, 1.0)]);
    if response.has_focus() {
        let [x, y] = arrows(ui, id, true);
        if x != 0.0 || y != 0.0 {
            new = Some([(hsv.s + x).clamp(0.0, 1.0), (hsv.v + y).clamp(0.0, 1.0)]);
        }
    }
    let [s, v] = new.unwrap_or([hsv.s, hsv.v]);
    response.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::Slider, true, "Saturation and value");
        info.current_text_value = Some(format!(
            "Saturation {:.0}%, value {:.0}%",
            s * 100.0,
            v * 100.0
        ));
        info
    });

    // Two gradients on top of each other: white to the hue, then clear to
    // black. Many small squares, because a gradient over two triangles bends.
    const N: usize = 16;
    let mut mesh = Mesh::default();
    for row in 0..=N {
        for column in 0..=N {
            let (x, y) = (column as f32 / N as f32, row as f32 / N as f32);
            let mix = |c: u8| (255.0 + (f32::from(c) - 255.0) * x) * (1.0 - y);
            let color = Color32::from_rgb(
                mix(hue.r()).round() as u8,
                mix(hue.g()).round() as u8,
                mix(hue.b()).round() as u8,
            );
            mesh.colored_vertex(rect.lerp_inside(vec2(x, y)), color);
        }
    }
    let at = |row: usize, column: usize| (row * (N + 1) + column) as u32;
    for row in 0..N {
        for column in 0..N {
            mesh.add_triangle(at(row, column), at(row, column + 1), at(row + 1, column));
            mesh.add_triangle(
                at(row, column + 1),
                at(row + 1, column + 1),
                at(row + 1, column),
            );
        }
    }
    ui.painter().add(Shape::mesh(mesh));
    let handle = rect.lerp_inside(vec2(s, 1.0 - v));
    ui.painter().circle(
        handle,
        6.0,
        Hsv { s, v, ..hsv }.screen(),
        Stroke::new(2.0, Color32::WHITE),
    );
    ui.painter()
        .circle_stroke(handle, 7.0, Stroke::new(1.0, Color32::BLACK));
    if response.has_focus() {
        focus_ring(ui, rect);
    }
    new
}

/// A strip of colours with a handle.
fn strip(
    ui: &mut Ui,
    id: Id,
    name: &str,
    value: f32,
    colors: &[Color32],
    clear: bool,
    drag: &mut Drag,
) -> Option<f32> {
    let (_, rect) = ui.allocate_space(vec2(PICKER, 16.0));
    let response = ui.interact(rect, id, Sense::click_and_drag());
    let mut new = pressed_at(ui, &response, drag).map(|at| at.x.clamp(0.0, 1.0));
    if response.has_focus() {
        let [x, _] = arrows(ui, id, false);
        if x != 0.0 {
            new = Some((value + x).clamp(0.0, 1.0));
        }
    }
    let shown = new.unwrap_or(value);
    response.widget_info(|| WidgetInfo::slider(true, f64::from(shown * 100.0), name));
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(100.0);
        node.add_action(Action::Increment);
        node.add_action(Action::Decrement);
    });

    if clear {
        checkerboard(ui, rect);
    }
    let mut mesh = Mesh::default();
    for (index, &color) in colors.iter().enumerate() {
        let x = index as f32 / (colors.len() - 1) as f32;
        mesh.colored_vertex(rect.lerp_inside(vec2(x, 0.0)), color);
        mesh.colored_vertex(rect.lerp_inside(vec2(x, 1.0)), color);
        if index > 0 {
            let i = index as u32 * 2;
            mesh.add_triangle(i - 2, i, i - 1);
            mesh.add_triangle(i, i + 1, i - 1);
        }
    }
    ui.painter().add(Shape::mesh(mesh));
    let x = rect.left() + shown * rect.width();
    let handle = Rect::from_center_size(pos2(x, rect.center().y), vec2(5.0, rect.height() + 2.0))
        .translate(vec2(
            (rect.left() + 2.5 - x).max(0.0) - (x - rect.right() + 2.5).max(0.0),
            0.0,
        ));
    ui.painter().rect(
        handle,
        2.0,
        Color32::WHITE,
        Stroke::new(1.0, Color32::BLACK),
        StrokeKind::Inside,
    );
    if response.has_focus() {
        focus_ring(ui, rect);
    }
    new
}

/// Where the pointer is held down, from 0 to 1 in both directions.
fn pressed_at(ui: &Ui, response: &Response, drag: &mut Drag) -> Option<egui::Vec2> {
    if !response.is_pointer_button_down_on() {
        return None;
    }
    if ui.input(|input| input.pointer.primary_pressed()) {
        drag.began = true;
        response.request_focus();
    }
    let at = response.interact_pointer_pos()?;
    Some((at - response.rect.min) / response.rect.size())
}

/// Arrow keys as steps of a hundredth, with Shift a tenth.
fn arrows(ui: &Ui, id: Id, vertical: bool) -> [f32; 2] {
    keep_keys(ui, id, true, vertical, false);
    let mut steps = [0.0; 2];
    for (modifiers, step) in [(Modifiers::NONE, 0.01), (Modifiers::SHIFT, 0.1)] {
        let count = |key| take_key(ui.ctx(), modifiers, key) as f32 * step;
        steps[0] += count(Key::ArrowRight) - count(Key::ArrowLeft);
        if vertical {
            steps[1] += count(Key::ArrowUp) - count(Key::ArrowDown);
        }
    }
    let asked = ui.input(|input| {
        input.num_accesskit_action_requests(id, Action::Increment) as f32
            - input.num_accesskit_action_requests(id, Action::Decrement) as f32
    });
    steps[0] += asked * 0.01;
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: LinearRgba, b: LinearRgba) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 2e-3)
    }

    #[test]
    fn half_grey_on_screen_is_a_fifth_of_the_light() {
        // The mistake this guards against is storing 0.5 for #808080.
        let grey = from_hex("#808080").expect("a colour");
        assert!((grey[0] - 0.2159).abs() < 1e-3, "{grey:?}");
        assert_eq!(to_hex(grey, false), "#808080");
    }

    #[test]
    fn every_hex_code_comes_back() {
        for value in 0..=255u8 {
            let text = format!("#{value:02X}{:02X}{:02X}", 255 - value, value / 2);
            assert_eq!(to_hex(from_hex(&text).expect("a colour"), false), text);
        }
        assert_eq!(from_hex("F80"), from_hex("#FF8800"));
        assert_eq!(from_hex("#12345"), None);
        assert_eq!(from_hex("#GG0000"), None);
    }

    #[test]
    fn hue_saturation_and_value_come_back() {
        for color in [
            [1.0, 0.2, 0.05, 1.0],
            [0.02, 0.9, 0.4, 0.5],
            [0.1, 0.1, 0.1, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.3, 0.0, 1.0, 1.0],
        ] {
            assert!(
                close(Hsv::from_linear(color).linear(color[3]), color),
                "{color:?}"
            );
        }
        let light = [8.0, 4.0, 2.0, 1.0];
        let hsv = Hsv::from_linear(light);
        assert!((hsv.stops - 3.0).abs() < 1e-5);
        let back = hsv.linear(1.0);
        assert!(
            light
                .iter()
                .zip(back)
                .all(|(a, b)| (a - b).abs() < 0.02 * a)
        );
    }
}
