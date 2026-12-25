//! The properties of what is chosen in the bank.

use game_audio::{ConcurrencyRule, ParamCurve};
use game_runtime::world::{BUSES, BankPart, BusSnapshot, SoundBank};
use live_link::level_document::AssetKind;
use studio_ui::controls::button::Button;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::points::{Axis, Points};
use studio_ui::controls::property::{AssetSpec, PropertyGrid, Rows};
use studio_ui::units::Unit;
use studio_ui::{Icon, Palette, RichText, ScrollArea, Ui};

use crate::Chosen;
use crate::document::Document;
use crate::library::Sounds;
use crate::nodes::Key;
use crate::trial::{Trial, folder};

mod event;
mod music;

/// What rows need to show and change parts of the bank.
pub struct Work<'a> {
    pub document: &'a mut Document,
    pub chosen: &'a mut Chosen,
    pub trial: &'a mut Trial,
    /// Parts of the event that are selected in its tree.
    pub selected: Vec<Key>,
    pub sounds: Sounds<'a>,
}

const NONE: &str = "None";

/// How loud something is, beside the file. Below -60 nobody hears it.
fn decibels() -> NumberSpec {
    NumberSpec::default()
        .unit(Unit::DECIBELS)
        .range(-60.0, 24.0)
        .speed(0.1)
        .decimals(0, 2)
}

fn semitones() -> NumberSpec {
    NumberSpec::default()
        .unit(Unit::SEMITONES)
        .range(-24.0, 24.0)
        .speed(0.05)
        .decimals(0, 2)
}

/// Where a filter begins to take high sounds away.
fn hertz() -> NumberSpec {
    NumberSpec::default()
        .unit(Unit::HERTZ)
        .range(60.0, 20_000.0)
        .speed(20.0)
        .decimals(0, 0)
}

fn seconds() -> NumberSpec {
    NumberSpec::default()
        .unit(Unit::TIME)
        .range(0.0, 600.0)
        .speed(0.01)
        .decimals(0, 3)
}

/// From silent to as loud as the file, and twice that at most.
fn twice() -> NumberSpec {
    NumberSpec::percent().range(0.0, 2.0)
}

/// Adds a button in a row of its own. `true` when it is pressed.
fn add(rows: &mut Rows<'_, '_>, name: &str) -> bool {
    let button = Button::new(name).icon(Icon::Plus);
    rows.ui().add(button).clicked()
}

fn note(rows: &mut Rows<'_, '_>, text: &str) {
    let ui = rows.ui();
    let weak = Palette::of(ui).text_weak;
    ui.label(RichText::new(text).color(weak));
}

fn names<T>(map: &std::collections::BTreeMap<String, T>) -> Vec<String> {
    map.keys().cloned().collect()
}

impl Work<'_> {
    /// The name of a part, which changes everywhere.
    fn name(&mut self, rows: &mut Rows<'_, '_>, part: BankPart<'_>) {
        let mut names = [part.name().to_owned()];
        let edit = rows.whole_text("Name", &mut names);
        if !edit.committed {
            return;
        }
        let [to] = names;
        let to = to.trim();
        if self.document.edit("Rename", |bank| bank.rename(part, to)) {
            *self.chosen = Chosen::renamed(part, to);
        }
    }

    /// A slot for a sound. New ones are written as paths in the project.
    fn sound(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        now: Option<&str>,
        set: impl FnOnce(&mut SoundBank, Option<String>) -> Result<(), String>,
    ) {
        let files: Vec<&str> = self.sounds.files.iter().map(String::as_str).collect();
        let spec = AssetSpec {
            kind: AssetKind::Sound.as_str(),
            icon: Icon::Sound,
            available: &files,
        };
        let folder = folder(self.document.path());
        let shown = now.map(|written| self.sounds.place(folder, written));
        let shown = shown.as_deref();
        self.document.file(rows, name, spec, shown, set);
    }

    /// A curve over the values of a parameter.
    fn curve(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        param: &str,
        up: Axis<'_>,
        now: &ParamCurve,
        set: impl FnOnce(&mut SoundBank, ParamCurve),
    ) {
        let bank = self.document.now();
        let ends = bank.events.params.get(param);
        let [low, high] = ends.map_or([0.0, 1.0], |def| [def.min, def.max].map(f64::from));
        // Points outside stay where they are until someone moves them.
        let xs = now.points.iter().map(|point| f64::from(point.0));
        let low = xs.clone().fold(low, f64::min);
        let high = xs.fold(high, f64::max).max(low + 1e-3);
        let across = NumberSpec::default().range(low, high);
        let across = across.speed((high - low) / 200.0).decimals(0, 3);
        let value = f64::from(self.trial.value(bank, param));
        let mut points: Vec<[f64; 2]> = (now.points.iter())
            .map(|&(x, y)| [f64::from(x), f64::from(y)])
            .collect();
        let done = Points::new(name, Axis::new(param, across), up)
            .most(game_audio::MAX_CURVE_POINTS)
            .now(Some(value))
            .show(rows.ui(), &mut points);
        let points = points.iter().map(|&[x, y]| (x as f32, y as f32));
        let curve = ParamCurve {
            points: points.collect(),
        };
        self.document.apply(name, done.edit, |bank| {
            set(bank, curve);
            Ok(())
        });
    }
}

pub fn show(ui: &mut Ui, work: &mut Work<'_>) {
    let chosen = work.chosen.clone();
    let bank = work.document.now().clone();
    ScrollArea::vertical()
        .id_salt("bank properties")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            PropertyGrid::new("Properties").show(ui, |rows| match &chosen {
                Chosen::Nothing => note(rows, "Nothing is chosen."),
                Chosen::Event(name) => event::show(rows, work, &bank, name),
                Chosen::Segment(name) => music::segment(rows, work, &bank, name),
                Chosen::Playlist(name) => music::playlist(rows, work, &bank, name),
                Chosen::State(name) => music::state(rows, work, &bank, name),
                Chosen::Transition(index) => music::transition(rows, work, &bank, *index),
                Chosen::Parameter(name) => parameter(rows, work, &bank, name),
                Chosen::Limit(name) => limit(rows, work, &bank, name),
                Chosen::Snapshot(name) => snapshot(rows, work, &bank, name),
            });
        });
}

fn parameter(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, bank: &SoundBank, name: &str) {
    let Some(def) = bank.events.params.get(name) else {
        return;
    };
    let (low, high) = (f64::from(def.min), f64::from(def.max));
    let speed = ((high - low) / 200.0).max(1e-3);
    let plain = NumberSpec::default().speed(speed).decimals(0, 3);
    rows.section("Parameter", |rows| {
        work.name(rows, BankPart::Parameter(name));
        let rows_of = [
            ("Lowest", low, plain.range(-1e6, high)),
            ("Highest", high, plain.range(low, 1e6)),
            (
                "At the start",
                f64::from(def.default),
                plain.range(low, high),
            ),
        ];
        for (at, (title, now, spec)) in rows_of.into_iter().enumerate() {
            work.document
                .number(rows, title, spec, None, now, |bank, to| {
                    if let Some(def) = bank.events.params.get_mut(name) {
                        let values = [&mut def.min, &mut def.max, &mut def.default];
                        *values.into_iter().nth(at).expect("there are three") = to as f32;
                        def.default = def.default.clamp(def.min, def.max);
                    }
                });
        }
    });
    note(rows, "A game sets it by name, for one sound or for all.");
}

const RULES: [(&str, ConcurrencyRule); 5] = [
    ("Stop the oldest", ConcurrencyRule::StopOldest),
    ("Stop the quietest", ConcurrencyRule::StopQuietest),
    ("Stop the farthest", ConcurrencyRule::StopFarthest),
    (
        "Stop the least important",
        ConcurrencyRule::StopLowestPriority,
    ),
    ("Do not play the new one", ConcurrencyRule::RejectNew),
];

fn limit(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, bank: &SoundBank, name: &str) {
    let Some(def) = bank.events.concurrency_groups.get(name) else {
        return;
    };
    rows.section("Limit", |rows| {
        work.name(rows, BankPart::Limit(name));
        let spec = NumberSpec::whole().range(1.0, f64::from(u16::MAX));
        let now = f64::from(def.max_instances);
        work.document
            .number(rows, "At once", spec, None, now, |bank, to| {
                if let Some(def) = bank.events.concurrency_groups.get_mut(name) {
                    def.max_instances = to as u16;
                }
            });
        let options = RULES.map(|(name, _)| name);
        let now = RULES.iter().position(|(_, rule)| *rule == def.rule);
        work.document
            .choice(rows, "One too many", &options, now, |bank, at| {
                if let Some(def) = bank.events.concurrency_groups.get_mut(name) {
                    def.rule = RULES[at].1;
                }
                Ok(())
            });
    });
}

/// A name of the mixer for people.
fn bus_title(bus: &str) -> String {
    let mut letters = bus.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    let title: String = first.chain(letters).collect();
    if title == "Master" {
        "Everything".to_owned()
    } else {
        title
    }
}

fn snapshot(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, bank: &SoundBank, name: &str) {
    let Some(def) = bank.snapshots.get(name) else {
        return;
    };
    rows.section("Snapshot", |rows| {
        work.name(rows, BankPart::Snapshot(name));
        let now = f64::from(def.default_fade_secs);
        work.document
            .number(rows, "Fade", seconds(), Some(0.25), now, |bank, to| {
                if let Some(def) = bank.snapshots.get_mut(name) {
                    def.default_fade_secs = to as f32;
                }
            });
        let heard = work.trial.snapshot() == Some(name);
        let label = if heard { "Hear It Without" } else { "Hear It" };
        if rows
            .ui()
            .add(Button::new(label).icon(Icon::Sound))
            .clicked()
        {
            work.trial.choose_snapshot(bank, (!heard).then_some(name));
        }
    });
    for (bus, now) in &def.buses {
        let title = bus_title(bus);
        let gone = rows.removable_section(&title, |rows| one_bus(rows, work, (name, bus), now));
        if gone {
            work.document.edit("Remove From Snapshot", |bank| {
                if let Some(def) = bank.snapshots.get_mut(name) {
                    def.buses.remove(bus);
                }
                Ok(())
            });
        }
    }
    let free = BUSES.iter().filter(|bus| {
        let mut taken = def.buses.keys();
        !taken.any(|name| name.eq_ignore_ascii_case(bus))
    });
    for bus in free {
        let label = format!("Change {}", bus_title(bus));
        if add(rows, &label) {
            work.document.edit("Add to Snapshot", |bank| {
                if let Some(def) = bank.snapshots.get_mut(name) {
                    let new = BusSnapshot {
                        volume: Some(1.0),
                        ..BusSnapshot::default()
                    };
                    def.buses.insert((*bus).to_owned(), new);
                }
                Ok(())
            });
        }
    }
}

/// What a snapshot does to one part of the mixer. What is left out stays as
/// it is when a game goes over to the snapshot.
fn one_bus(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    (name, bus): (&str, &str),
    now: &BusSnapshot,
) {
    let change = |bank: &mut SoundBank, change: &dyn Fn(&mut BusSnapshot)| {
        let def = bank.snapshots.get_mut(name);
        if let Some(set) = def.and_then(|def| def.buses.get_mut(bus)) {
            change(set);
        }
    };
    let document = &mut *work.document;
    document.toggle(rows, "Sets volume", now.volume.is_some(), |bank, on| {
        change(bank, &|set| set.volume = on.then_some(1.0));
    });
    if let Some(volume) = now.volume {
        let volume = f64::from(volume);
        document.number(rows, "Volume", twice(), Some(1.0), volume, |bank, to| {
            change(bank, &|set| set.volume = Some(to as f32));
        });
    }
    const MUTE: [&str; 3] = ["Leave as it is", "Silent", "Heard"];
    let at = match now.mute {
        None => 0,
        Some(true) => 1,
        Some(false) => 2,
    };
    document.choice(rows, "Mute", &MUTE, Some(at), |bank, at| {
        let mute = [None, Some(true), Some(false)][at];
        change(bank, &|set| set.mute = mute);
        Ok(())
    });
    const FILTER: [&str; 3] = ["Leave as it is", "Off", "Muffled"];
    let at = match now.low_pass_hz {
        None => 0,
        Some(None) => 1,
        Some(Some(_)) => 2,
    };
    document.choice(rows, "Filter", &FILTER, Some(at), |bank, at| {
        let filter = [None, Some(None), Some(Some(1000.0))][at];
        change(bank, &|set| set.low_pass_hz = filter);
        Ok(())
    });
    if let Some(Some(cutoff)) = now.low_pass_hz {
        let cutoff = f64::from(cutoff);
        document.number(rows, "Up to", hertz(), None, cutoff, |bank, to| {
            change(bank, &|set| set.low_pass_hz = Some(Some(to as f32)));
        });
    }
    let echoes = now.reverb_send.is_some();
    document.toggle(rows, "Sets reverb", echoes, |bank, on| {
        change(bank, &|set| set.reverb_send = on.then_some(0.0));
    });
    if let Some(send) = now.reverb_send {
        let (share, send) = (NumberSpec::percent(), f64::from(send));
        document.number(rows, "Reverb", share, None, send, |bank, to| {
            change(bank, &|set| set.reverb_send = Some(to as f32));
        });
    }
}
