//! The property grid: names on the left, controls on the right.
//!
//! Every row edits the same property of one or many objects. When they differ,
//! the control says “Mixed”, and a change applies to all of them. A row whose
//! value is not the default shows a button that resets it.

use egui::accesskit::{Action, Orientation, Role};
use egui::{
    CursorIcon, DragAndDrop, Id, Key, Modifiers, Popup, PopupCloseBehavior, Rect, Sense, Stroke,
    StrokeKind, Ui, UiBuilder, WidgetInfo, pos2, vec2,
};

use super::button::{Button, checkbox_with};
use super::choice::choice;
use super::color::{ColorSpec, LinearRgba, color_field};
use super::drag;
use super::number::{NumberField, NumberSpec, same};
use super::search::{Entry, SearchList, fuzzy_match};
use super::slider::slider;
use super::text::TextField;
use super::{
    Edit, describe, elided, focus_ring, keep_keys, load, store, take_key, text_at, text_beside,
};
use crate::Icon;
use crate::theme::{Palette, RADIUS, body, body_medium, size, small, space};

/// An asset that is dragged over the interface. Asset browsers give a list of
/// them to [`drag::carry`], which also works from one window to another and with
/// the keyboard. A slot takes [`egui::Response::dnd_set_drag_payload`] as well.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetDrag {
    /// What sort of asset it is, such as `texture`.
    pub kind: String,
    pub path: String,
}

/// What an asset slot takes and offers.
#[derive(Clone, Copy, Debug)]
pub struct AssetSpec<'a> {
    /// Has to be the same as [`AssetDrag::kind`]. Empty takes every kind.
    pub kind: &'a str,
    pub icon: Icon,
    /// Everything the slot can be set to, as paths.
    pub available: &'a [&'a str],
}

/// A property grid. Rows are added in the closure given to
/// [`PropertyGrid::show`].
#[must_use = "show it with .show(ui, ..)"]
pub struct PropertyGrid<'a> {
    name: &'a str,
    filter: &'a str,
}

/// Rows are added through this.
pub struct Rows<'u, 'a> {
    ui: &'u mut Ui,
    id: Id,
    filter: &'a str,
    /// Of every row. Measured once, so a row cannot push the next one wider.
    width: f32,
    /// Share of the width that names take.
    split: f32,
    /// Heading of the current section, matched by the filter too.
    section: String,
    section_open: bool,
    row: usize,
    shown: usize,
    inherited: Option<Inherited>,
}

/// Of a value that comes from somewhere else as long as nobody gives another.
#[derive(Clone, Copy)]
struct Inherited {
    given: bool,
    reset: bool,
}

const RESET: f32 = 20.0;
/// A panel narrower than this cuts rows off, because controls need some room.
const NARROWEST: f32 = 160.0;

impl<'a> PropertyGrid<'a> {
    pub fn new(name: &'a str) -> Self {
        Self { name, filter: "" }
    }

    /// Shows only rows whose name or section fits this text.
    pub fn filter(mut self, filter: &'a str) -> Self {
        self.filter = filter;
        self
    }

    pub fn show<R>(self, ui: &mut Ui, add: impl FnOnce(&mut Rows<'_, 'a>) -> R) -> R {
        let id = ui.scope_id().with(self.name).with("property grid");
        let width = ui.available_width().max(NARROWEST);
        // It follows the width of the panel until somebody moves it.
        let moved: Option<f32> = ui.data(|data| data.get_temp(id));
        let mut split = moved.unwrap_or_else(|| usual_split(width));
        let top = ui.cursor().top();
        let builder = UiBuilder::new()
            .id_salt(self.name)
            .accessibility_role(Role::Form)
            .accessibility_label(self.name);
        let result = ui
            .scope_builder(builder, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let mut rows = Rows {
                    ui,
                    id,
                    filter: self.filter,
                    width,
                    split,
                    section: String::new(),
                    section_open: true,
                    row: 0,
                    shown: 0,
                    inherited: None,
                };
                let result = add(&mut rows);
                let (shown, ui) = (rows.shown, rows.ui);
                describe(ui.ctx(), ui.unique_id(), ui.min_rect(), |_| {});
                if shown == 0 && !self.filter.is_empty() {
                    ui.label(
                        egui::RichText::new("No property fits the filter")
                            .color(Palette::of(ui).text_weak),
                    );
                }
                result
            })
            .inner;
        let bottom = ui.min_rect().bottom();
        splitter(ui, id, &mut split, width, top, bottom);
        if moved.is_some() || split != usual_split(width) {
            ui.data_mut(|data| data.insert_temp(id, split));
        }
        result
    }
}

/// The share for names at first: enough for most of them where the controls keep room for three
/// numbers with their letters, and in a wide panel not so much that the eye loses the row on the way
/// to its control.
fn usual_split(width: f32) -> f32 {
    let enough = (width - 150.0).min(110.0);
    (width * 0.36).max(enough).min(200.0) / width
}

/// The line between names and controls can be moved.
fn splitter(ui: &mut Ui, id: Id, split: &mut f32, width: f32, top: f32, bottom: f32) {
    if bottom <= top {
        return;
    }
    let left = ui.min_rect().left();
    let x = left + *split * width;
    let bar = Rect::from_min_max(pos2(x - 6.0, top), pos2(x, bottom));
    let id = id.with("splitter");
    let response = ui
        .interact(bar, id, Sense::click_and_drag())
        .on_hover_and_drag_cursor(CursorIcon::ResizeColumn);
    if response.dragged() {
        *split += response.drag_delta().x / width;
    }
    if response.double_clicked() {
        *split = usual_split(width);
    }
    if response.has_focus() {
        keep_keys(ui, id, true, false, false);
        let steps = take_key(ui.ctx(), Modifiers::NONE, Key::ArrowRight) as f32
            - take_key(ui.ctx(), Modifiers::NONE, Key::ArrowLeft) as f32;
        *split += steps * 0.02;
    }
    *split = split.clamp(0.15, 0.7);
    response.widget_info(|| WidgetInfo::labeled(Role::Splitter, true, "Name column width"));
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_orientation(Orientation::Vertical);
        node.set_numeric_value(f64::from(*split * 100.0).round());
    });
    if response.has_focus() || response.dragged() {
        let x = ui.painter().round_to_pixel_center(x - 3.0);
        ui.painter()
            .vline(x, bar.y_range(), Stroke::new(1.0, Palette::of(ui).focus));
    }
}

impl<'a> Rows<'_, 'a> {
    pub fn ui(&mut self) -> &mut Ui {
        self.ui
    }

    /// A heading that opens and closes the rows below it. While a filter is
    /// set, every section is open.
    pub fn section(&mut self, title: &str, add: impl FnOnce(&mut Self)) {
        let id = self.id.with("section").with(title);
        let mut open: bool = self.ui.data(|data| data.get_temp(id)).unwrap_or(true);
        let filtering = !self.filter.is_empty();
        if !filtering {
            open = section_heading(self.ui, title, open);
            self.ui.data_mut(|data| data.insert_temp(id, open));
        }
        let outer = std::mem::replace(&mut self.section, title.to_owned());
        let outer_open = std::mem::replace(&mut self.section_open, open || filtering);
        if self.section_open {
            add(self);
            if !filtering {
                self.ui.add_space(space::S);
            }
        }
        self.section = outer;
        self.section_open = outer_open;
    }

    /// A section for something that can be taken away, with a button for that
    /// in its heading. Returns whether the button was pressed.
    pub fn removable_section(&mut self, title: &str, add: impl FnOnce(&mut Self)) -> bool {
        let heading = self.ui.cursor().left_top();
        let filtering = !self.filter.is_empty();
        self.section(title, add);
        if filtering {
            return false;
        }
        let area = Rect::from_min_size(
            pos2(heading.x + self.width - RESET - 2.0, heading.y + 2.0),
            vec2(RESET, RESET),
        );
        let builder = UiBuilder::new()
            .id_salt(self.id.with("remove").with(title))
            .max_rect(area)
            .layout(egui::Layout::left_to_right(egui::Align::Center));
        let name = format!("Remove {title}");
        let button = Button::icon_only(Icon::Trash, &name).size(RESET);
        self.ui.new_child(builder).add(button).clicked()
    }

    /// One row. `add` gets the space right of the name and an id for the row.
    /// Returns nothing when the filter hides the row.
    pub fn row<R>(
        &mut self,
        name: &str,
        reset: Option<&mut dyn FnMut()>,
        add: impl FnOnce(&mut Ui, Id, f32) -> R,
    ) -> Option<(R, bool)> {
        self.row += 1;
        if !self.filter.is_empty() {
            let text = format!("{} {}", self.section, name);
            fuzzy_match(self.filter, &text)?;
        }
        self.shown += 1;
        let p = Palette::of(self.ui);
        let label_width = (self.width * self.split).floor();
        let id = self.id.with(&self.section).with(name);
        let ui = &mut *self.ui;
        let (_, rect) = ui.allocate_space(vec2(self.width, size::CONTROL));
        let (label, rest) = rect.split_left_right_at_x(rect.left() + label_width);
        let (control, side) = rest.split_left_right_at_x(rest.right() - RESET - 2.0);

        let room = label.width() - 14.0;
        let ink = if ui.is_enabled() {
            p.text
        } else {
            p.text_disabled
        };
        let galley = elided(ui.painter(), name, body(), ink, room);
        let cut = galley.elided;
        text_at(ui.painter(), label.left() + 6.0, label.center().y, galley);
        if cut {
            ui.interact(label, id.with("label"), Sense::hover())
                .on_hover_text(name);
        }

        // Placed by hand, so the controls of all rows line up.
        let place = |ui: &mut Ui, what: &str, area: Rect| {
            let builder = UiBuilder::new()
                .id_salt(id.with(what))
                .max_rect(area)
                .layout(egui::Layout::left_to_right(egui::Align::Center));
            let mut child = ui.new_child(builder);
            child.spacing_mut().item_spacing.x = 0.0;
            child
        };
        let mut child = place(ui, "control", control);
        let result = add(&mut child, id, control.width());
        let taller = child.min_rect().bottom() - rect.bottom();
        let mut was_reset = false;
        if let Some(reset) = reset {
            let button_name = format!("Reset {name}");
            let button = Button::icon_only(Icon::Reset, &button_name).size(RESET);
            let side = side.with_min_x(side.right() - RESET);
            if place(ui, "reset", side).add(button).clicked() {
                reset();
                was_reset = true;
            }
        }
        if taller > 0.5 {
            ui.add_space(taller);
        }
        Some((result, was_reset))
    }

    /// For a value that comes from another file, say, unless one is `given` here. Then the row that
    /// `add` makes has a button to reset it. Returns whether that was pressed.
    pub fn inherited(&mut self, given: bool, add: impl FnOnce(&mut Self)) -> bool {
        let reset = false;
        let outer = self.inherited.replace(Inherited { given, reset });
        add(self);
        std::mem::replace(&mut self.inherited, outer).is_some_and(|it| it.reset)
    }

    /// Runs a row whose values can go back to a default.
    fn value_row<T: Clone + PartialEq>(
        &mut self,
        name: &str,
        values: &mut [T],
        default: Option<T>,
        add: impl FnOnce(&mut Ui, Id, f32, &mut [T]) -> Edit,
    ) -> Edit {
        let changed = match (self.inherited, &default) {
            (Some(inherited), _) => inherited.given,
            (None, Some(default)) => values.iter().any(|value| value != default),
            (None, None) => false,
        };
        let mut noop = || {};
        let reset: Option<&mut dyn FnMut()> = if changed { Some(&mut noop) } else { None };
        let mut edit = Edit::NONE;
        let shown = self.row(name, reset, |ui, id, width| {
            edit = add(ui, id, width, values);
        });
        let pressed = matches!(shown, Some((_, true)));
        if let Some(inherited) = self.inherited.as_mut().filter(|_| pressed) {
            inherited.reset = true;
            return Edit::NONE;
        }
        if let (true, Some(default)) = (pressed, default) {
            values.fill(default);
            edit = Edit::INSTANT;
        }
        edit
    }

    pub fn number(
        &mut self,
        name: &str,
        values: &mut [f64],
        spec: NumberSpec,
        default: Option<f64>,
    ) -> Edit {
        self.value_row(name, values, default, |ui, id, width, values| {
            NumberField::new(name, spec)
                .default_value(default)
                .width(width)
                .id(id)
                .show(ui, values)
                .edit
        })
    }

    /// A slider and a number field for the same value.
    pub fn slider(
        &mut self,
        name: &str,
        values: &mut [f64],
        spec: NumberSpec,
        default: Option<f64>,
    ) -> Edit {
        self.value_row(name, values, default, |ui, id, width, values| {
            let number = 64.0_f32.min(width / 2.0);
            let mut edit = Edit::NONE;
            ui.push_id(id, |ui| {
                let mut value = values.first().copied().unwrap_or(spec.min);
                let slid = slider(ui, name, &mut value, &spec, width - number - space::S).edit;
                if slid.value_changed() {
                    values.fill(value);
                }
                edit |= slid;
                ui.add_space(space::S);
                edit |= NumberField::new(&format!("{name} value"), spec)
                    .default_value(default)
                    .width(number)
                    .show(ui, values)
                    .edit;
            });
            edit
        })
    }

    /// A vector of two to four numbers.
    pub fn vector<const N: usize>(
        &mut self,
        name: &str,
        values: &mut [[f64; N]],
        spec: NumberSpec,
        default: Option<[f64; N]>,
    ) -> Edit {
        const LETTERS: [&str; 4] = ["X", "Y", "Z", "W"];
        const { assert!(N >= 1 && N <= 4) };
        self.value_row(name, values, default, |ui, id, width, values| {
            let p = Palette::of(ui);
            let gap = 3.0;
            let each = (width - gap * (N as f32 - 1.0)) / N as f32;
            let mut edit = Edit::NONE;
            for axis in 0..N {
                if axis > 0 {
                    ui.add_space(gap);
                }
                let mut numbers: Vec<f64> = values.iter().map(|value| value[axis]).collect();
                let long = format!("{name} {}", LETTERS[axis]);
                let part = NumberField::new(&long, spec)
                    .axis(LETTERS[axis], p.axis[axis])
                    .default_value(default.map(|default| default[axis]))
                    .width(each)
                    .id(id.with(axis))
                    .show(ui, &mut numbers)
                    .edit;
                if part.value_changed() {
                    for (value, number) in values.iter_mut().zip(&numbers) {
                        value[axis] = *number;
                    }
                }
                edit |= part;
            }
            edit
        })
    }

    /// The least and the most that something can be. The least never passes the
    /// most: it takes it along.
    pub fn between(
        &mut self,
        name: &str,
        values: &mut [[f64; 2]],
        spec: NumberSpec,
        default: Option<[f64; 2]>,
    ) -> Edit {
        self.value_row(name, values, default, |ui, id, width, values| {
            let gap = 14.0;
            let each = (width - gap) / 2.0;
            let mut edit = Edit::NONE;
            for (end, word) in ["least", "most"].into_iter().enumerate() {
                if end > 0 {
                    let (rect, _) = ui.allocate_exact_size(vec2(gap, 1.0), Sense::hover());
                    let weak = Stroke::new(1.0, Palette::of(ui).text_weak);
                    let middle = ui.painter().round_to_pixel_center(rect.center().y);
                    let dash = rect.shrink2(vec2(4.0, 0.0)).x_range();
                    ui.painter().hline(dash, middle, weak);
                }
                let mut numbers: Vec<f64> = values.iter().map(|value| value[end]).collect();
                let part = NumberField::new(&format!("{name} {word}"), spec)
                    .default_value(default.map(|default| default[end]))
                    .width(each)
                    .id(id.with(end))
                    .show(ui, &mut numbers)
                    .edit;
                if part.value_changed() {
                    for (value, number) in values.iter_mut().zip(&numbers) {
                        value[end] = *number;
                        value[1 - end] = match end {
                            0 => value[1].max(*number),
                            _ => value[0].min(*number),
                        };
                    }
                }
                edit |= part;
            }
            edit
        })
    }

    pub fn color(
        &mut self,
        name: &str,
        values: &mut [LinearRgba],
        spec: ColorSpec,
        default: Option<LinearRgba>,
    ) -> Edit {
        self.value_row(name, values, default, |ui, id, width, values| {
            ui.push_id(id, |ui| color_field(ui, name, values, spec, width).edit)
                .inner
        })
    }

    pub fn choice(
        &mut self,
        name: &str,
        values: &mut [usize],
        options: &[&str],
        default: Option<usize>,
    ) -> Edit {
        self.value_row(name, values, default, |ui, id, width, values| {
            ui.push_id(id, |ui| choice(ui, name, options, values, width).edit)
                .inner
        })
    }

    pub fn toggle(&mut self, name: &str, values: &mut [bool], default: Option<bool>) -> Edit {
        self.value_row(name, values, default, |ui, id, _, values| {
            ui.push_id(id, |ui| checkbox_with(ui, name, values, false).edit)
                .inner
        })
    }

    pub fn text(&mut self, name: &str, values: &mut [String], default: Option<String>) -> Edit {
        self.value_row(name, values, default, |ui, id, width, values| {
            let mixed = !same(values);
            let mut text = if mixed {
                ui.data(|data| data.get_temp(id.with("mixed")))
                    .unwrap_or_default()
            } else {
                values[0].clone()
            };
            let outcome = TextField::new(name)
                .hint(if mixed { "Mixed" } else { "" })
                .width(width)
                .id(id)
                .show(ui, &mut text);
            let mut edit = outcome.edit;
            if mixed {
                // Nothing changes until the new text is there in full.
                ui.data_mut(|data| data.insert_temp(id.with("mixed"), text.clone()));
                edit = Edit::instant_if(edit.committed && !text.is_empty());
            }
            if edit.value_changed() {
                values.fill(text);
            }
            if edit.committed || edit.cancelled {
                ui.data_mut(|data| data.remove::<String>(id.with("mixed")));
            }
            edit
        })
    }

    /// Text that counts only when it is typed in full, for names and the like
    /// that a half typed one could not be.
    pub fn whole_text(&mut self, name: &str, values: &mut [String]) -> Edit {
        let mut done = Edit::NONE;
        self.row(name, None, |ui, id, width| {
            done = whole_text(ui, id, name, values, width);
        });
        done
    }

    /// The same as [`Self::whole_text`] for one of a list, which can go. The
    /// second is `true` if it was asked to.
    pub fn removable_text(&mut self, name: &str, value: &mut String) -> (Edit, bool) {
        let mut done = (Edit::NONE, false);
        self.row(name, None, |ui, id, width| {
            let room = width - size::CONTROL - 2.0;
            done.0 = whole_text(ui, id, name, std::slice::from_mut(value), room);
            ui.add_space(2.0);
            let label = format!("Remove {name}");
            let button = Button::icon_only(Icon::Trash, &label).size(size::CONTROL);
            done.1 = ui.add(button).clicked();
        });
        done
    }

    /// A slot for an asset. It takes assets dragged onto it and opens a search
    /// over everything available.
    pub fn asset(
        &mut self,
        name: &str,
        values: &mut [Option<String>],
        spec: AssetSpec<'_>,
    ) -> Edit {
        self.value_row(name, values, Some(None), |ui, id, width, values| {
            asset_slot(ui, id, name, values, spec, width)
        })
    }
}

/// Draws a section heading and returns whether the section is open.
pub fn section_heading(ui: &mut Ui, title: &str, mut open: bool) -> bool {
    let p = Palette::of(ui);
    let height = size::CONTROL + 2.0;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    if response.clicked() {
        open = !open;
    }
    if response.has_focus() {
        keep_keys(ui, response.id, true, false, false);
        if take_key(ui.ctx(), Modifiers::NONE, Key::ArrowRight) > 0 {
            open = true;
        }
        if take_key(ui.ctx(), Modifiers::NONE, Key::ArrowLeft) > 0 {
            open = false;
        }
    }
    let asked = |action| ui.input(|input| input.has_accesskit_action_request(response.id, action));
    open = (open || asked(Action::Expand)) && !asked(Action::Collapse);
    response.widget_info(|| WidgetInfo::labeled(Role::DisclosureTriangle, true, title));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_expanded(open);
        node.add_action(if open {
            Action::Collapse
        } else {
            Action::Expand
        });
    });
    let fill = if response.hovered() {
        p.button_hover
    } else {
        p.bar
    };
    ui.painter().rect_filled(rect, RADIUS, fill);
    let arrow = Rect::from_center_size(
        pos2(rect.left() + 11.0, rect.center().y),
        egui::Vec2::splat(12.0),
    );
    let icon = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    icon.paint(ui.painter(), arrow, p.text_weak);
    let galley = elided(
        ui.painter(),
        title,
        body_medium(),
        p.text,
        rect.width() - 28.0,
    );
    text_at(ui.painter(), rect.left() + 22.0, rect.center().y, galley);
    if response.has_focus() {
        focus_ring(ui, rect);
    }
    open
}

fn whole_text(ui: &mut Ui, id: Id, name: &str, values: &mut [String], width: f32) -> Edit {
    let same = same(values);
    let draft = id.with("draft");
    let kept: Option<String> = ui.data(|data| data.get_temp(draft));
    let first = values.first().filter(|_| same).cloned().unwrap_or_default();
    let mut text = kept.unwrap_or_else(|| first.clone());
    let out = TextField::new(name)
        .hint(if same { "" } else { "Mixed" })
        .width(width)
        .id(id)
        .show(ui, &mut text);
    if out.edit.committed || out.edit.cancelled {
        ui.data_mut(|data| data.remove::<String>(draft));
        if out.edit.committed && text != first {
            values.fill(text);
            return Edit::INSTANT;
        }
    } else if out.response.has_focus() {
        ui.data_mut(|data| data.insert_temp(draft, text));
    } else {
        ui.data_mut(|data| data.remove::<String>(draft));
    }
    Edit::NONE
}

#[derive(Clone, Default)]
struct SlotState {
    query: String,
    was_open: bool,
}

fn asset_slot(
    ui: &mut Ui,
    id: Id,
    name: &str,
    values: &mut [Option<String>],
    spec: AssetSpec<'_>,
    width: f32,
) -> Edit {
    let p = Palette::of(ui);
    let enabled = ui.is_enabled();
    let (_, rect) = ui.allocate_space(vec2(width, size::CONTROL));
    let response = ui.interact(rect, id, Sense::click());
    let mixed = !same(values);
    let current = values.first().cloned().flatten();
    let text = if mixed {
        "Mixed".to_owned()
    } else {
        current.clone().unwrap_or_else(|| "None".to_owned())
    };
    response.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::ComboBox, enabled, name);
        info.current_text_value = Some(text.clone());
        info
    });

    let mut new: Option<Option<String>> = None;
    let takes = |asset: &AssetDrag| spec.kind.is_empty() || asset.kind == spec.kind;
    let dragged = DragAndDrop::payload::<AssetDrag>(ui.ctx());
    let mut fits = enabled && dragged.is_some_and(|asset| takes(&asset));
    let mut over = fits && response.contains_pointer();
    if fits && let Some(asset) = response.dnd_release_payload::<AssetDrag>() {
        new = Some(Some(asset.path.clone()));
        response.request_focus();
    }
    // Of several assets, the first one that fits.
    let fitting = |carried: &drag::Carried| {
        let assets = carried.items::<AssetDrag>()?;
        assets.iter().find(|asset| takes(asset)).cloned()
    };
    fits |= enabled && drag::carried(ui.ctx()).is_some_and(|it| fitting(&it).is_some());
    if let Some(held) = drag::quietly_over(ui, &response, |it| fitting(it).is_some()) {
        over = true;
        if held.dropped {
            new = fitting(&held.carried).map(|asset| Some(asset.path));
            // Undo is meant for this now, and not for the list it came from.
            response.request_focus();
        }
    }

    let outline = if over {
        Stroke::new(2.0, p.focus)
    } else if fits {
        Stroke::new(1.0, p.focus)
    } else if response.hovered() && enabled {
        Stroke::new(1.0, p.control_border)
    } else {
        Stroke::new(1.0, p.border)
    };
    let fill = if enabled { p.field } else { p.panel };
    ui.painter()
        .rect(rect, RADIUS, fill, outline, StrokeKind::Inside);
    let icon = Rect::from_center_size(
        pos2(rect.left() + 13.0, rect.center().y),
        egui::Vec2::splat(size::ICON),
    );
    spec.icon.paint(ui.painter(), icon, p.text_weak);
    let set = current.is_some() && !mixed;
    let room = rect.width() - 28.0 - if set { size::CONTROL } else { 6.0 };
    let (folder, file) = text.rsplit_once('/').unwrap_or(("", &text));
    let ink = match (enabled, set) {
        (false, _) => p.text_disabled,
        (true, true) => p.text,
        (true, false) => p.text_weak,
    };
    let galley = elided(ui.painter(), file, body(), ink, room);
    let used = galley.size().x + 8.0;
    if !folder.is_empty() && room - used > 40.0 {
        let folder = elided(ui.painter(), folder, small(), p.text_weak, room - used);
        text_beside(
            ui.painter(),
            rect.left() + 26.0 + used,
            rect.center().y,
            &galley,
            folder,
        );
    }
    text_at(ui.painter(), rect.left() + 26.0, rect.center().y, galley);
    if response.has_focus() {
        focus_ring(ui, rect);
        if take_key(ui.ctx(), Modifiers::NONE, Key::Backspace)
            + take_key(ui.ctx(), Modifiers::NONE, Key::Delete)
            > 0
        {
            new = Some(None);
        }
    }
    if set && enabled {
        let at = Rect::from_min_size(
            pos2(rect.right() - size::CONTROL, rect.top()),
            vec2(size::CONTROL, size::CONTROL),
        );
        let label = format!("Clear {name}");
        let mut child = ui.new_child(UiBuilder::new().id_salt(id.with("clear")).max_rect(at));
        if child
            .add(Button::icon_only(Icon::Close, &label).size(size::CONTROL))
            .clicked()
        {
            new = Some(None);
        }
    }

    let state_id = id.with("slot");
    let mut state: SlotState = load(ui, state_id);
    let mut measuring = false;
    let shown = Popup::menu(&response)
        .kind(egui::PopupKind::Popup)
        .gap(2.0)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .accessible_name(format!("Choose {name}"))
        .show(|ui| {
            ui.set_width(rect.width().max(280.0));
            let field = id.with("search");
            if !state.was_open {
                state.query.clear();
                ui.memory_mut(|memory| memory.request_focus(field));
                // The first frame only measures. A field nobody can see cannot
                // keep the focus.
                measuring = ui.is_sizing_pass();
            }
            let entries: Vec<Entry<'_>> = spec
                .available
                .iter()
                .map(|path| {
                    let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
                    Entry {
                        text: file,
                        detail: folder,
                        right: String::new(),
                        icon: Some(spec.icon),
                        enabled: true,
                    }
                })
                .collect();
            let found = SearchList {
                name: "Search assets",
                hint: "Search",
                rows: 8,
            }
            .show(ui, field, &mut state.query, &entries, |_| 0);
            if let Some(index) = found.picked {
                new = Some(Some(spec.available[index].to_owned()));
                ui.close();
            }
        });
    if state.was_open && new.is_some() {
        response.request_focus();
    }
    state.was_open = shown.is_some() && !measuring;
    store(ui, state_id, state);

    let Some(new) = new else {
        return Edit::NONE;
    };
    let changed = values.iter().any(|value| *value != new);
    values.fill(new);
    Edit::instant_if(changed)
}
