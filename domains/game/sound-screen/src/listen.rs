//! What someone hears, and from where.

use studio_ui::controls::button::Button;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::PropertyGrid;
use studio_ui::egui::WidgetInfo;
use studio_ui::units::Unit;
use studio_ui::{Icon, Palette, Rect, Sense, Ui, accesskit, vec2};

use game_runtime::world::SoundBank;

use crate::Chosen;
use crate::document::Document;
use crate::nodes;
use crate::trial::Trial;

/// Values that make a difference to what is chosen.
fn values(bank: &SoundBank, chosen: &Chosen) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    match chosen {
        Chosen::Event(name) => {
            let event = bank.event(name);
            let all = event.into_iter().flat_map(|event| &event.bindings);
            names.extend(all.map(|binding| binding.param.clone()));
        }
        Chosen::Segment(name) | Chosen::Playlist(name) | Chosen::State(name) => {
            let pieces = bank.music.segments_of(name);
            let pieces = pieces
                .iter()
                .filter_map(|name| bank.music.segments.get(name));
            let curves = pieces.flat_map(|piece| &piece.layers);
            let curves = curves.filter_map(|layer| layer.param_curve.as_ref());
            names.extend(curves.map(|(param, _)| param.clone()));
        }
        Chosen::Parameter(name) => names.push(name.clone()),
        _ => {}
    }
    names.sort();
    names.dedup();
    names
}

/// `true` when the button to play or stop is pressed.
pub fn show(ui: &mut Ui, document: &Document, trial: &mut Trial, chosen: &Chosen) -> bool {
    let mut pressed = false;
    let bank = document.now();
    let playing = !trial.is_silent();
    ui.horizontal(|ui| {
        let (icon, name) = match playing {
            true => (Icon::Stop, "Stop"),
            false => (Icon::Play, "Play"),
        };
        ui.add_enabled_ui(playing || chosen.tune().is_some(), |ui| {
            pressed = ui.add(Button::new(name).icon(icon)).clicked();
        });
        meter(ui, trial.loudness);
    });
    PropertyGrid::new("Listen").show(ui, |rows| {
        if let Chosen::Event(name) = chosen {
            let spec = NumberSpec::length().range(0.0, 100.0).speed(0.1);
            let mut distance = [f64::from(trial.distance)];
            let edit = rows.slider("Distance", &mut distance, spec, Some(0.0));
            if edit.value_changed() {
                trial.go(distance[0] as f32);
            }
            if bank.event(name).is_some_and(|event| event.cone.is_some()) {
                let spec = NumberSpec::angle().range(0.0, std::f64::consts::PI);
                let mut turned = [f64::from(trial.turned)];
                let edit = rows.slider("Turned away", &mut turned, spec, Some(0.0));
                if edit.value_changed() {
                    trial.turn(turned[0] as f32);
                }
            }
        }
        for name in values(bank, chosen) {
            let Some(def) = bank.events.params.get(&name) else {
                continue;
            };
            let (low, high) = (f64::from(def.min), f64::from(def.max));
            if low >= high {
                continue;
            }
            let spec = NumberSpec::default().range(low, high);
            let spec = spec.speed((high - low) / 200.0).decimals(0, 3);
            let mut value = [f64::from(trial.value(bank, &name))];
            let start = Some(f64::from(def.default));
            let edit = rows.slider(&name, &mut value, spec, start);
            if edit.value_changed() {
                trial.set(&name, value[0] as f32);
            }
        }
        if let Chosen::Event(event) = chosen
            && let Some(event) = bank.event(event)
        {
            for (state, cases) in nodes::states(&event.root) {
                let mut options = vec!["Not set"];
                options.extend(cases.iter().map(String::as_str));
                let now = trial.state(&state);
                let now = now.and_then(|now| cases.iter().position(|case| case == now));
                let mut at = [now.map_or(0, |at| at + 1)];
                if rows.choice(&state, &mut at, &options, None).value_changed() {
                    let to = at[0].checked_sub(1).map_or("", |at| cases[at].as_str());
                    trial.set_state(&state, to);
                }
            }
        }
        if !bank.snapshots.is_empty() {
            let names: Vec<&String> = bank.snapshots.keys().collect();
            let mut options = vec!["None"];
            options.extend(names.iter().map(|name| name.as_str()));
            let now = trial.snapshot();
            let now = now.and_then(|now| names.iter().position(|name| *name == now));
            let mut at = [now.map_or(0, |at| at + 1)];
            if rows
                .choice("Mixer", &mut at, &options, None)
                .value_changed()
            {
                let to = at[0].checked_sub(1).map(|at| names[at].as_str());
                trial.choose_snapshot(bank, to);
            }
        }
    });
    pressed
}

/// How loud it is, from silence at -60 dB to as loud as it gets.
fn meter(ui: &mut Ui, loudness: f32) {
    let size = vec2(ui.available_width() - 4.0, 8.0);
    let (area, response) = ui.allocate_exact_size(size, Sense::hover());
    let loud = 20.0 * loudness.max(1e-6).log10();
    response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Meter, true, "Loudness"));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_numeric_value(f64::from(loud.max(-60.0)));
    });
    let text = match loud > -60.0 {
        true => format!("{loud:.1} {}", Unit::DECIBELS.shown),
        false => "Silent".to_owned(),
    };
    response.on_hover_text(text);
    let p = Palette::of(ui);
    ui.painter().rect_filled(area, 2.0, p.field);
    let share = ((loud + 60.0) / 60.0).clamp(0.0, 1.0);
    let filled = Rect::from_min_size(area.min, vec2(area.width() * share, area.height()));
    let ink = match loud {
        loud if loud > -1.0 => p.error,
        loud if loud > -6.0 => p.warning,
        _ => p.success,
    };
    ui.painter().rect_filled(filled, 2.0, ink);
}
