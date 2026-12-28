//! The properties of what is chosen: things on the timeline, keys, tracks, or
//! else the sequence itself. Several things of a kind change together.

use std::collections::BTreeMap;
use std::sync::Arc;

use live_link::level_document::AssetKind;
use sequence::{Blend, ClipDef, Ease, Ends, Fill, Past};
use studio_ui::controls::button::Button;
use studio_ui::controls::color::{ColorSpec, to_linear, to_srgb};
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{AssetSpec, PropertyGrid, Rows};
use studio_ui::units::Unit;
use studio_ui::{Edit, Icon, Palette, RichText, ScrollArea, Ui};
use words::{Book, Reader};

use crate::film::{Chosen, CurveId, Film, Item, Kind, is_color, is_switch};
use crate::list::spec_of;
use crate::ops::{self, Side, Way};
use crate::rows::RowId;
use crate::stage::ValueKind;
use crate::{Around, SequenceScreen, paths};

/// What dragged sequence files say that they are.
pub(crate) const SEQUENCE_KIND: &str = "sequence";

const PASTS: [(Past, &str); 5] = [
    (Past::Stay, "Stays as It Is"),
    (Past::On, "Straight On"),
    (Past::Again, "Again and Again"),
    (Past::Further, "Again, From Where It Was"),
    (Past::Mirror, "There and Back"),
];
const FILLS: [(Fill, &str); 3] = [
    (Fill::Nothing, "Nothing of It"),
    (Fill::Stay, "Stands Still"),
    (Fill::On, "Goes On"),
];
const BLENDS: [(Blend, &str); 4] = [
    (Blend::Soft, "Soft"),
    (Blend::Even, "Even"),
    (Blend::Early, "Early"),
    (Blend::Late, "Late"),
];
const WAYS: [Way; 4] = [Way::Smooth, Way::Linear, Way::Hold, Way::Hand];
const GAME_CAMERA: &str = "The Game's Camera";
const NOBODY: &str = "Nobody";
const EVERYWHERE: &str = "Everywhere";

fn seconds(low: f64) -> NumberSpec {
    let spec = NumberSpec::default().range(low, f64::from(sequence::MAX_SECONDS));
    spec.decimals(0, 3).speed(0.02).unit(Unit::TIME)
}

fn speeds() -> NumberSpec {
    NumberSpec::percent().range(0.01, 100.0)
}

fn note(rows: &mut Rows<'_, '_>, text: &str) {
    let ui = rows.ui();
    let weak = Palette::of(ui).text_weak;
    ui.label(RichText::new(text).color(weak));
}

fn button(rows: &mut Rows<'_, '_>, name: &str, icon: Icon) -> bool {
    let button = Button::new(name).icon(icon);
    rows.ui().add(button).clicked()
}

/// `3 Clips`, or `Clip`.
fn heading(kind: Kind, count: usize) -> String {
    match count {
        1 => kind.word().to_owned(),
        count => format!("{count} {}s", kind.word()),
    }
}

/// Changes something of an item, whatever kind it is.
macro_rules! with {
    ($film:expr, $item:expr, $list:ident, $it:ident => $body:expr) => {
        if let Some($it) = $film.own.$list.get_mut($item.at) {
            $body
        }
    };
}

fn clip(film: &mut Film, item: Item) -> Option<&mut ClipDef> {
    film.role_mut(item.role)?.clips.get_mut(item.at)
}

impl SequenceScreen {
    pub(crate) fn properties(&mut self, ui: &mut Ui, around: &mut Around<'_>) {
        self.lanes.details = Some(ui.max_rect());
        ScrollArea::vertical()
            .id_salt("cutscene properties")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                PropertyGrid::new("Properties").show(ui, |rows| self.show_rows(rows, around));
            });
    }

    fn show_rows(&mut self, rows: &mut Rows<'_, '_>, around: &mut Around<'_>) {
        if !self.chosen.is_empty() {
            for kind in Kind::ALL {
                let items = self.chosen.items.iter().copied();
                let items: Vec<Item> = items.filter(|item| item.kind == kind).collect();
                if !items.is_empty() {
                    let title = heading(kind, items.len());
                    rows.section(&title, |rows| self.item_rows(rows, kind, &items, around));
                }
            }
            if !self.chosen.keys.is_empty() {
                let title = match self.chosen.keys.len() {
                    1 => "Key".to_owned(),
                    count => format!("{count} Keys"),
                };
                rows.section(&title, |rows| self.key_rows(rows));
            }
            return;
        }
        let film = self.document.now();
        let roles: Vec<usize> = (self.tracks.iter())
            .filter_map(|track| match track {
                RowId::Role(role) => Some(*role),
                _ => None,
            })
            .collect();
        let curves = self
            .tracks
            .iter()
            .filter(|track| !matches!(track, RowId::Role(_)));
        let mut curves: Vec<CurveId> = curves.flat_map(|track| track.curves(film)).collect();
        curves.sort_unstable();
        curves.dedup();
        curves.retain(|id| film.curve(*id).is_some_and(|curve| curve.0.len() > 1));
        if !roles.is_empty() {
            let title = match roles.len() {
                1 => "Role".to_owned(),
                count => format!("{count} Roles"),
            };
            rows.section(&title, |rows| self.role_rows(rows, &roles, around));
        }
        let values = self.said_values();
        if !values.is_empty() {
            rows.section("At the Playhead", |rows| {
                self.value_rows(rows, &values, around);
            });
        }
        if !curves.is_empty() {
            rows.section("Outside the Keys", |rows| self.past_rows(rows, &curves));
        }
        if roles.is_empty() {
            self.sequence_rows(rows);
        }
    }

    // --- The sequence ------------------------------------------------------

    fn sequence_rows(&mut self, rows: &mut Rows<'_, '_>) {
        let own = self.document.now().own.clone();
        let (roles, keys) = (self.film().roles.len(), self.film().keys());
        rows.section("Sequence", |rows| {
            let clock = self.times();
            let document = &mut self.document;
            document.number(
                rows,
                "Length",
                seconds(0.01),
                None,
                own.length.into(),
                |film, to| {
                    film.own.length = clock.tidy(to);
                },
            );
            let spec = NumberSpec::default()
                .range(1.0, 240.0)
                .decimals(0, 3)
                .speed(0.1);
            let now = f64::from(own.frames);
            document.number(
                rows,
                "Frames per Second",
                spec,
                Some(30.0),
                now,
                |film, to| {
                    film.own.frames = to as f32;
                },
            );
            let ends = [
                (Ends::Back, "Everything Goes Back"),
                (Ends::Stay, "Everything Stays"),
                (Ends::Again, "It Begins Again"),
            ];
            let at = ends.iter().position(|(ends, _)| *ends == own.ends);
            document.choice(
                rows,
                "At the End",
                &ends.map(|(_, name)| name),
                at,
                |film, at| {
                    film.own.ends = ends[at].0;
                    Ok(())
                },
            );
            // The game takes it as in colour codes, like all colours of its screens.
            let [r, g, b] = own.fade_color.map(to_linear);
            let mut values = [[r, g, b, 1.0]];
            let black = Some([0.0, 0.0, 0.0, 1.0]);
            let edit = rows.color(
                "Colour of the Fade",
                &mut values,
                ColorSpec::default(),
                black,
            );
            document.apply("Colour of the Fade", edit, |film| {
                let [r, g, b, _] = values[0];
                film.own.fade_color = [r, g, b].map(to_srgb);
                Ok(())
            });
            let word = |count: usize, one: &str, more: &str| match count {
                1 => format!("1 {one}"),
                count => format!("{count} {more}"),
            };
            let (roles, keys) = (word(roles, "role", "roles"), word(keys, "key", "keys"));
            note(rows, &format!("{roles}, {keys}"));
        });
    }

    fn past_rows(&mut self, rows: &mut Rows<'_, '_>, curves: &[CurveId]) {
        for (name, side) in [
            ("Before the First Key", Side::Start),
            ("After the Last Key", Side::End),
        ] {
            let film = self.document.now();
            let end = usize::from(side == Side::End);
            let mut values: Vec<usize> = (curves.iter())
                .filter_map(|id| {
                    let past = film.curve(*id)?.1[end];
                    PASTS.iter().position(|(other, _)| *other == past)
                })
                .collect();
            let edit = rows.choice(name, &mut values, &PASTS.map(|(_, name)| name), Some(0));
            self.document.apply(name, edit, |film| {
                if let Some(at) = values.first() {
                    ops::set_past(film, curves, side, PASTS[*at].0);
                }
                Ok(())
            });
        }
    }

    /// The tracks of colours and switches that are chosen, by role and value. All others are
    /// numbers, which the list has fields for.
    fn said_values(&self) -> Vec<(usize, usize)> {
        let film = self.document.now();
        let chosen = self.tracks.iter().filter_map(|track| match *track {
            RowId::Value(role, value) | RowId::Curve(CurveId::Value { role, value, .. }) => {
                Some((role, value))
            }
            _ => None,
        });
        let mut found: Vec<(usize, usize)> = chosen.collect();
        found.sort_unstable();
        found.dedup();
        found.retain(|&(role, value)| {
            let id = CurveId::Value {
                role,
                value,
                part: 0,
            };
            let def = film.value_of(id).filter(|_| !film.is_curve_locked(id));
            def.is_some_and(|def| is_switch(&def.of) || is_color(&def.of, def.parts.len()))
        });
        found
    }

    /// Colours and switches as they are at the playhead. Changing one makes keys there.
    fn value_rows(
        &mut self,
        rows: &mut Rows<'_, '_>,
        values: &[(usize, usize)],
        around: &mut Around<'_>,
    ) {
        let at = self.times().tidy(self.time);
        for &(role, value) in values {
            let ids = |part| CurveId::Value { role, value, part };
            let film = self.document.now();
            let Some(def) = film.value_of(ids(0)) else {
                continue;
            };
            let name = format!("{} {}", film.roles[role].name, def.of);
            let switch = is_switch(&def.of);
            let mut now = Vec::new();
            for part in 0..def.parts.len() {
                let said = film.curve(ids(part)).and_then(|curve| curve.at(self.time));
                now.push(
                    said.or_else(|| self.value_now(around.stage, ids(part)))
                        .unwrap_or(1.0),
                );
            }
            let (edit, now) = if switch {
                let mut on = [now[0] >= 0.5];
                let edit = rows.toggle(&name, &mut on, None);
                (edit, vec![f32::from(u8::from(on[0]))])
            } else {
                let mut color = [[now[0], now[1], now[2], 1.0]];
                let spec = ColorSpec {
                    alpha: false,
                    hdr: true,
                };
                let edit = rows.color(&name, &mut color, spec, None);
                (edit, color[0][..3].to_vec())
            };
            self.document.apply("Key", edit, |film| {
                for (part, now) in now.iter().enumerate() {
                    ops::set_key(film, ids(part), at, *now);
                }
                Ok(())
            });
        }
    }

    // --- Roles -------------------------------------------------------------

    fn role_rows(&mut self, rows: &mut Rows<'_, '_>, roles: &[usize], around: &mut Around<'_>) {
        let film = self.document.now();
        if let [role] = *roles {
            let def = film.roles[role].clone();
            let mut values = [def.name.clone()];
            let edit = rows.whole_text("Name", &mut values);
            if edit.committed && values[0] != def.name {
                self.rename(&RowId::Role(role), &values[0]);
            }
            let known = around.files.prefabs.iter();
            let mut prefabs: Vec<&str> = known.map(String::as_str).collect();
            if let Some(now) = def.spawn.as_deref().filter(|now| !prefabs.contains(now)) {
                prefabs.push(now);
            }
            if !prefabs.is_empty() {
                let at = def
                    .spawn
                    .as_deref()
                    .and_then(|now| prefabs.iter().position(|p| *p == now));
                let mut names = vec!["Nothing"];
                names.extend(&prefabs);
                let mut values = [at.map_or(0, |at| at + 1)];
                let edit = rows.choice("Made From", &mut values, &names, None);
                let to = values[0].checked_sub(1).map(|at| prefabs[at].to_owned());
                self.document.apply("Made From", edit, |film| {
                    if let Some(role) = film.role_mut(role) {
                        role.spawn = to;
                    }
                    Ok(())
                });
            }
            let mut objects = around.stage.objects();
            if !objects.is_empty() {
                let players = around.stage.players();
                let player = players.get(&def.name);
                let now = player.and_then(|player| objects.iter().position(|o| o == player));
                let nobody = match def.spawn {
                    Some(_) => "Made for It",
                    None => "Nobody",
                };
                let mut names = vec![nobody];
                names.extend(objects.iter().map(String::as_str));
                let mut values = [now.map_or(0, |at| at + 1)];
                let edit = rows.choice("Played By", &mut values, &names, None);
                if edit.live {
                    let object = values[0].checked_sub(1);
                    let object = object.map(|at| objects.swap_remove(at));
                    self.casting
                        .push(crate::Casting::Give(def.name.clone(), object));
                }
                if now.is_none() && def.spawn.is_none() {
                    note(rows, "Nobody in the level plays this role.");
                }
            }
        }
        let film = self.document.now();
        let mut values: Vec<String> = roles
            .iter()
            .map(|&r| film.roles[r].folder.clone())
            .collect();
        let edit = rows.whole_text("Folder", &mut values);
        self.document.apply("Folder", edit, |film| {
            for (&role, folder) in roles.iter().zip(values) {
                if let Some(role) = film.role_mut(role) {
                    let parts = folder
                        .split('/')
                        .map(str::trim)
                        .filter(|part| !part.is_empty());
                    role.folder = parts.collect::<Vec<_>>().join("/");
                }
            }
            Ok(())
        });
        let film = self.document.now();
        let mut values: Vec<bool> = roles
            .iter()
            .map(|&r| film.roles[r].color.is_some())
            .collect();
        let colored = values.iter().any(|on| *on);
        let edit = rows.toggle("Own Colour", &mut values, Some(false));
        self.document.apply("Own Colour", edit, |film| {
            for (&role, on) in roles.iter().zip(values) {
                if let Some(role) = film.role_mut(role) {
                    role.color = on.then(|| role.color.unwrap_or([0.2, 0.5, 0.8]));
                }
            }
            Ok(())
        });
        if colored {
            let film = self.document.now();
            let color = |role: &usize| {
                let [r, g, b] = film.roles[*role].color.unwrap_or_default();
                [r, g, b, 1.0]
            };
            let mut values: Vec<[f32; 4]> = roles.iter().map(color).collect();
            let edit = rows.color("Colour", &mut values, ColorSpec::default(), None);
            self.document.apply("Colour", edit, |film| {
                for (&role, [r, g, b, _]) in roles.iter().zip(values) {
                    if let Some(role) = film.role_mut(role) {
                        role.color = Some([r, g, b]);
                    }
                }
                Ok(())
            });
        }
        // Something else that can change. What all of them have is offered.
        let film = self.document.now();
        let mut kinds: Option<Vec<ValueKind>> = None;
        for &role in roles {
            let role = &film.roles[role];
            let mut own = around.stage.values(&role.name);
            own.retain(|kind| role.values.iter().all(|value| value.of != kind.of));
            kinds = Some(match kinds {
                Some(before) => before
                    .into_iter()
                    .filter(|kind| own.contains(kind))
                    .collect(),
                None => own,
            });
        }
        let kinds = kinds.unwrap_or_default();
        if !kinds.is_empty() {
            let mut names = vec!["Choose…"];
            names.extend(kinds.iter().map(|kind| kind.of.as_str()));
            let mut values = [0];
            let edit = rows.choice("New Track For", &mut values, &names, None);
            if edit.live
                && let Some(kind) = values[0].checked_sub(1).and_then(|at| kinds.get(at))
            {
                self.add_value(roles, kind);
            }
        }
    }

    /// One of a few words for each of the clips.
    fn words<T: Copy + PartialEq>(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        known: &[(T, &str)],
        items: &[Item],
        of: impl Fn(&mut ClipDef) -> &mut T,
    ) {
        let film = self.document.now();
        let word = |item: &Item| {
            let mut clip = film.roles.get(item.role)?.clips.get(item.at)?.clone();
            let now = *of(&mut clip);
            known.iter().position(|(word, _)| *word == now)
        };
        let mut values: Vec<usize> = items.iter().filter_map(word).collect();
        let names: Vec<&str> = known.iter().map(|(_, name)| *name).collect();
        let edit = rows.choice(name, &mut values, &names, Some(0));
        self.document.apply(name, edit, |film| {
            for (&item, at) in items.iter().zip(values) {
                if let Some(clip) = clip(film, item) {
                    *of(clip) = known[at].0;
                }
            }
            Ok(())
        });
    }

    pub(crate) fn add_value(&mut self, roles: &[usize], kind: &ValueKind) {
        let done = self.document.edit("Add Track", |film| {
            for &role in roles {
                if let Some(role) = film.role_mut(role) {
                    role.values.push(sequence::ValueDef {
                        of: kind.of.clone(),
                        parts: vec![sequence::Curve::default(); kind.parts.max(1)],
                        ..sequence::ValueDef::default()
                    });
                }
            }
            Ok(())
        });
        if done {
            let film = self.document.now();
            let keys: Vec<String> = roles.iter().map(|r| RowId::Role(*r).key(film)).collect();
            self.open.extend(keys);
        }
    }

    // --- Things on the timeline --------------------------------------------

    /// A number that each of the items has.
    fn numbers(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        (spec, default): (NumberSpec, Option<f64>),
        items: &[Item],
        get: impl Fn(&Film, Item) -> Option<f32>,
        set: impl Fn(&mut Film, Item, f32),
    ) {
        let film = self.document.now();
        let mut values: Vec<f64> = (items.iter())
            .map(|&item| get(film, item).unwrap_or_default().into())
            .collect();
        let edit = rows.number(name, &mut values, spec, default);
        self.document.apply(name, edit, |film| {
            for (&item, value) in items.iter().zip(values) {
                set(film, item, value as f32);
            }
            Ok(())
        });
    }

    fn switches_of(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        items: &[Item],
        get: impl Fn(&Film, Item) -> Option<bool>,
        set: impl Fn(&mut Film, Item, bool),
    ) {
        let film = self.document.now();
        let mut values: Vec<bool> = (items.iter())
            .map(|&item| get(film, item).unwrap_or_default())
            .collect();
        let edit = rows.toggle(name, &mut values, None);
        self.document.apply(name, edit, |film| {
            for (&item, value) in items.iter().zip(values) {
                set(film, item, value);
            }
            Ok(())
        });
    }

    fn texts(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        items: &[Item],
        get: impl Fn(&Film, Item) -> Option<String>,
        set: impl Fn(&mut Film, Item, String),
    ) {
        let film = self.document.now();
        let mut values: Vec<String> = (items.iter())
            .map(|&item| get(film, item).unwrap_or_default())
            .collect();
        let edit = rows.whole_text(name, &mut values);
        self.document.apply(name, edit, |film| {
            for (&item, value) in items.iter().zip(values) {
                set(film, item, value);
            }
            Ok(())
        });
    }

    /// Whether one of these texts is in the files of the languages.
    fn has_keys(&self, items: &[Item], get: impl Fn(&Film, Item) -> Option<String>) -> bool {
        let film = self.film();
        let text = |item: &Item| get(film, *item);
        (items.iter().filter_map(text)).any(|text| words::taken_apart(&text).is_some())
    }

    /// Slots for a text that every language has for itself. Without one, the words of the source
    /// stay.
    fn keys(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        items: &[Item],
        book: Option<&Arc<Book>>,
        get: impl Fn(&Film, Item) -> Option<String>,
        set: impl Fn(&mut Film, Item, String),
    ) {
        let nothing = Arc::default();
        let book = book.unwrap_or(&nothing);
        if book.is_empty() && !self.has_keys(items, &get) {
            return;
        }
        let film = self.document.now();
        let key = |text: String| words::taken_apart(&text).map(|(key, _)| key);
        let mut values: Vec<Option<String>> = (items.iter())
            .map(|&item| get(film, item).and_then(key))
            .collect();
        let source = book.table(book.source());
        let available: Vec<&str> = (source.iter())
            .flat_map(|table| table.texts.keys().map(String::as_str))
            .collect();
        let spec = AssetSpec {
            kind: "text",
            icon: Icon::Letter,
            available: &available,
        };
        let edit = rows.asset(name, &mut values, spec);
        self.document.apply(name, edit, |film| {
            for (&item, to) in items.iter().zip(values) {
                match (to, get(film, item)) {
                    (Some(key), _) => set(film, item, words::live(&key, &BTreeMap::new())),
                    (None, Some(text)) if words::taken_apart(&text).is_some() => {
                        let words = Reader::new(book.clone(), None).show(&text).into_owned();
                        set(film, item, words);
                    }
                    (None, _) => {}
                }
            }
            Ok(())
        });
    }

    /// One of several names. What is chosen but not in the list is shown too.
    fn names(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        (mut names, empty): (Vec<String>, Option<&str>),
        items: &[Item],
        get: impl Fn(&Film, Item) -> Option<String>,
        set: impl Fn(&mut Film, Item, Option<String>),
    ) {
        let film = self.document.now();
        let now: Vec<Option<String>> = items.iter().map(|&item| get(film, item)).collect();
        for other in now.iter().flatten() {
            if !names.contains(other) {
                names.push(other.clone());
            }
        }
        let first = usize::from(empty.is_some());
        let options: Vec<&str> = (empty.into_iter())
            .chain(names.iter().map(String::as_str))
            .collect();
        let place = |now: &Option<String>| match now {
            Some(now) => names
                .iter()
                .position(|name| name == now)
                .map_or(0, |at| at + first),
            None => 0,
        };
        let mut values: Vec<usize> = now.iter().map(place).collect();
        let edit = rows.choice(name, &mut values, &options, None);
        self.document.apply(name, edit, |film| {
            for (&item, at) in items.iter().zip(values) {
                let name = at.checked_sub(first).and_then(|at| names.get(at));
                set(film, item, name.cloned());
            }
            Ok(())
        });
    }

    /// A slot for a file. `now` and what `set` gets begin at the folder of the
    /// sequence.
    #[expect(
        clippy::too_many_arguments,
        reason = "a slot says a lot about its files"
    )]
    fn file(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        kind: &str,
        icon: Icon,
        available: &[String],
        now: Option<&str>,
        set: impl FnOnce(&mut Film, Option<String>) -> Result<(), String>,
    ) {
        let folder = self.folder().to_owned();
        let available: Vec<&str> = available.iter().map(String::as_str).collect();
        let spec = AssetSpec {
            kind,
            icon,
            available: &available,
        };
        let now = now.map(|now| paths::place(&folder, now).unwrap_or_else(|| now.to_owned()));
        self.document
            .file(rows, name, spec, now.as_deref(), |film, to| {
                set(film, to.map(|to| paths::write(&folder, &to)))
            });
    }

    /// When things begin. They change places on the way, so that every step of a
    /// drag begins with how it was.
    fn starts(&mut self, rows: &mut Rows<'_, '_>, items: &[Item]) {
        let film = self.document.now();
        let mut values: Vec<f64> = (items.iter())
            .map(|&item| film.at(item).unwrap_or_default().into())
            .collect();
        let edit = rows.number("At", &mut values, seconds(0.0), None);
        let clock = self.times();
        self.anew("Move", edit, |film, chosen| {
            let mut only = chosen.clone();
            only.items
                .retain(|item| items.first().is_some_and(|one| one.kind == item.kind));
            let others = chosen
                .items
                .difference(&only.items)
                .copied()
                .collect::<Vec<_>>();
            let mut times = values.iter();
            let now = ops::change_items(film, &only, |item| {
                if let Some(time) = times.next() {
                    *item.at_mut() = clock.tidy(*time);
                }
            });
            chosen.items = now.into_iter().chain(others).collect();
        });
    }

    /// A change that begins again from the first film in every frame of a drag.
    fn anew(&mut self, label: &str, edit: Edit, change: impl FnOnce(&mut Film, &mut Chosen)) {
        if !edit.any() {
            return;
        }
        if edit.began || self.before.is_none() {
            self.before = Some((self.film().clone(), self.chosen.clone()));
        }
        if let Some((film, chosen)) = &self.before {
            let mut now = chosen.clone();
            if !edit.cancelled {
                self.document.apply(label, edit, |new| {
                    new.clone_from(film);
                    change(new, &mut now);
                    Ok(())
                });
            } else {
                self.document.apply(label, edit, |_| Ok(()));
            }
            if edit.live || edit.cancelled {
                self.chosen = now;
                self.chosen.keep(self.document.now());
            }
        }
        if edit.committed || edit.cancelled {
            self.before = None;
        }
    }

    /// How long things last that say so themselves.
    fn lengths(&mut self, rows: &mut Rows<'_, '_>, items: &[Item]) {
        let clock = self.times();
        let spec = seconds(0.001);
        self.numbers(
            rows,
            "Length",
            (spec, None),
            items,
            Film::length,
            move |film, item, to| {
                let to = clock.tidy(to.into()).max(0.001);
                crate::film::list_mut!(film, item.kind, item.role, list => {
                    if let Some(item) = list.get_mut(item.at) {
                        crate::film::Timed::set_length(item, to);
                    }
                });
            },
        );
    }

    fn item_rows(
        &mut self,
        rows: &mut Rows<'_, '_>,
        kind: Kind,
        items: &[Item],
        around: &mut Around<'_>,
    ) {
        match kind {
            Kind::Clip => self.clip_rows(rows, items, around),
            Kind::Hold => self.hold_rows(rows, items, around),
            Kind::Cut => self.cut_rows(rows, items),
            Kind::Shot => self.shot_rows(rows, items, around),
            Kind::Sound => self.sound_rows(rows, items, around),
            Kind::Mark => self.mark_rows(rows, items),
            Kind::Line => self.line_rows(rows, items, around.files.words),
            Kind::Note => self.note_rows(rows, items),
        }
    }

    fn clip_rows(&mut self, rows: &mut Rows<'_, '_>, items: &[Item], around: &mut Around<'_>) {
        let get = |film: &Film, item: Item| film.roles.get(item.role)?.clips.get(item.at).cloned();
        let film = self.document.now();
        // Clips of the first figure. Others with the same skeleton have them too.
        let first = items[0];
        let (Some(role), Some(now)) = (film.roles.get(first.role), get(film, first)) else {
            return;
        };
        let role = role.name.clone();
        let file = now
            .file
            .as_deref()
            .and_then(|file| paths::place(self.folder(), file));
        let known = self.clips.get(&(role.clone(), file.clone())).cloned();
        let known = known.unwrap_or_else(|| around.stage.clips(&role, file.as_deref()));
        if known.is_empty() {
            self.texts(
                rows,
                "Clip",
                items,
                |f, i| Some(get(f, i)?.clip),
                |film, item, to| {
                    if let Some(clip) = clip(film, item) {
                        clip.clip = to;
                    }
                },
            );
            note(rows, "No figure in the level says which clips it has.");
        } else {
            let names = known.iter().map(|(name, _)| name.clone()).collect();
            let set = |film: &mut Film, item: Item, to: Option<String>| {
                if let Some((clip, to)) = clip(film, item).zip(to) {
                    clip.clip = to;
                }
            };
            self.names(
                rows,
                "Clip",
                (names, None),
                items,
                |f, i| Some(get(f, i)?.clip),
                set,
            );
        }
        let models = around.files.models;
        let all = items.to_vec();
        let kind = AssetKind::Model.as_str();
        let file = now.file.as_deref();
        self.file(
            rows,
            "From Another Model",
            kind,
            Icon::Mesh,
            models,
            file,
            move |film, to| {
                for item in all {
                    if let Some(clip) = clip(film, item) {
                        clip.file.clone_from(&to);
                    }
                }
                Ok(())
            },
        );
        self.starts(rows, items);
        self.lengths(rows, items);
        let set = |film: &mut Film, item: Item, to| {
            if let Some(clip) = clip(film, item) {
                clip.start = to;
            }
        };
        let start = |film: &Film, item: Item| Some(get(film, item)?.start);
        self.numbers(
            rows,
            "Begins In It At",
            (seconds(0.0), Some(0.0)),
            items,
            start,
            set,
        );
        let set = |film: &mut Film, item: Item, to| {
            if let Some(clip) = clip(film, item) {
                clip.speed = to;
            }
        };
        let speed = |film: &Film, item: Item| Some(get(film, item)?.speed);
        self.numbers(rows, "Speed", (speeds(), Some(1.0)), items, speed, set);
        let looping = |film: &Film, item: Item| Some(get(film, item)?.looping);
        self.switches_of(rows, "Loops", items, looping, |film, item, to| {
            if let Some(clip) = clip(film, item) {
                clip.looping = to;
            }
        });
        let set = |film: &mut Film, item: Item, to| {
            if let Some(clip) = clip(film, item) {
                clip.blend_in = to;
            }
        };
        let blend = |film: &Film, item: Item| Some(get(film, item)?.blend_in);
        self.numbers(
            rows,
            "Blend In",
            (seconds(0.0), Some(0.0)),
            items,
            blend,
            set,
        );
        let set = |film: &mut Film, item: Item, to| {
            if let Some(clip) = clip(film, item) {
                clip.blend_out = to;
            }
        };
        let blend = |film: &Film, item: Item| Some(get(film, item)?.blend_out);
        self.numbers(
            rows,
            "Blend Out",
            (seconds(0.0), Some(0.0)),
            items,
            blend,
            set,
        );
        self.words(rows, "Shape of the Blend", &BLENDS, items, |clip| {
            &mut clip.blend
        });
        self.words(rows, "Before It", &FILLS, items, |clip| &mut clip.before);
        self.words(rows, "After It", &FILLS, items, |clip| &mut clip.after);
        let film = self.document.now();
        let lengths: Vec<(Item, f32)> = (items.iter())
            .filter_map(|&item| {
                let role = film.roles.get(item.role)?;
                let clip = role.clips.get(item.at)?;
                let all = self.clip_length(&role.name, clip)?;
                Some((item, ((all - clip.start) / clip.speed).max(0.05)))
            })
            .collect();
        if !lengths.is_empty() && button(rows, "As Long as the Clip Is", Icon::Play) {
            let clock = self.times();
            self.document.edit("Length", |film| {
                for (item, length) in lengths {
                    if let Some(clip) = clip(film, item) {
                        clip.length = clock.tidy(length.into());
                    }
                }
                Ok(())
            });
        }
    }

    fn hold_rows(&mut self, rows: &mut Rows<'_, '_>, items: &[Item], around: &mut Around<'_>) {
        fn hold(film: &mut Film, item: Item) -> Option<&mut sequence::HoldDef> {
            film.role_mut(item.role)?.holds.get_mut(item.at)
        }
        let get = |film: &Film, item: Item| film.roles.get(item.role)?.holds.get(item.at).cloned();
        let film = self.document.now();
        let Some(now) = get(film, items[0]) else {
            return;
        };
        // Nobody holds on to themselves.
        let own: Vec<&str> = items
            .iter()
            .map(|i| film.roles[i.role].name.as_str())
            .collect();
        let mut names = film.names();
        names.retain(|name| !own.contains(&name.as_str()));
        let set = |film: &mut Film, item: Item, to: Option<String>| {
            if let Some((hold, to)) = hold(film, item).zip(to) {
                hold.to = to;
            }
        };
        self.names(
            rows,
            "To",
            (names, None),
            items,
            |f, i| Some(get(f, i)?.to),
            set,
        );
        let joints = around.stage.joints(&now.to);
        let joint = |film: &Film, item: Item| get(film, item)?.joint;
        let middle = Some("All of It");
        self.names(
            rows,
            "Joint",
            (joints, middle),
            items,
            joint,
            |film, item, to| {
                if let Some(hold) = hold(film, item) {
                    hold.joint = to;
                }
            },
        );
        self.starts(rows, items);
        let length = self.length();
        let to_end = |film: &Film, item: Item| Some(get(film, item)?.length.is_none());
        self.switches_of(rows, "To the End", items, to_end, |film, item, on| {
            if let Some(hold) = hold(film, item) {
                let rest = (length - f64::from(hold.at)).max(0.1) as f32;
                hold.length = (!on).then_some(hold.length.unwrap_or(rest));
            }
        });
        if items.iter().all(|item| self.film().length(*item).is_some()) {
            self.lengths(rows, items);
        }
    }

    fn cut_rows(&mut self, rows: &mut Rows<'_, '_>, items: &[Item]) {
        let names = self.film().names();
        let camera = |film: &Film, item: Item| film.own.cuts.get(item.at)?.camera.clone();
        let game = Some(GAME_CAMERA);
        self.names(
            rows,
            "Camera",
            (names, game),
            items,
            camera,
            |film, item, to| {
                with!(film, item, cuts, cut => cut.camera = to);
            },
        );
        self.starts(rows, items);
        let blend = |film: &Film, item: Item| Some(film.own.cuts.get(item.at)?.blend);
        let set = |film: &mut Film, item: Item, to| with!(film, item, cuts, cut => cut.blend = to);
        self.numbers(
            rows,
            "Goes Over In",
            (seconds(0.0), Some(0.0)),
            items,
            blend,
            set,
        );
    }

    fn shot_rows(&mut self, rows: &mut Rows<'_, '_>, items: &[Item], around: &mut Around<'_>) {
        let own = self.path().to_owned();
        let others = around.files.sequences.iter().filter(|path| **path != own);
        let others: Vec<String> = others.cloned().collect();
        let now = self
            .film()
            .own
            .shots
            .get(items[0].at)
            .map(|shot| shot.sequence.clone());
        let all = items.to_vec();
        let now = now.as_deref();
        self.file(
            rows,
            "Sequence",
            SEQUENCE_KIND,
            Icon::Play,
            &others,
            now,
            move |film, to| {
                let to = to.ok_or_else(|| "a shot needs a sequence".to_owned())?;
                for item in all {
                    with!(film, item, shots, shot => shot.sequence.clone_from(&to));
                }
                Ok(())
            },
        );
        self.starts(rows, items);
        self.lengths(rows, items);
        let start = |film: &Film, item: Item| Some(film.own.shots.get(item.at)?.start);
        let set =
            |film: &mut Film, item: Item, to| with!(film, item, shots, shot => shot.start = to);
        self.numbers(
            rows,
            "Begins In It At",
            (seconds(0.0), Some(0.0)),
            items,
            start,
            set,
        );
        let speed = |film: &Film, item: Item| Some(film.own.shots.get(item.at)?.speed);
        let set =
            |film: &mut Film, item: Item, to| with!(film, item, shots, shot => shot.speed = to);
        self.numbers(rows, "Speed", (speeds(), Some(1.0)), items, speed, set);
        if items.len() == 1 && button(rows, "Open the Shot", Icon::Folder) {
            self.lanes.waiting.push("open_shot");
        }
    }

    fn sound_rows(&mut self, rows: &mut Rows<'_, '_>, items: &[Item], around: &mut Around<'_>) {
        let get = |film: &Film, item: Item| film.own.sounds.get(item.at).cloned();
        let Some(now) = get(self.film(), items[0]) else {
            return;
        };
        let is_bank = now.event.is_some();
        let all = items.to_vec();
        let (kind, files) = match is_bank {
            true => (AssetKind::SoundBank, around.files.banks),
            false => (AssetKind::Sound, around.files.sounds),
        };
        let sound = Some(now.sound.as_str());
        let kind = kind.as_str();
        self.file(
            rows,
            "Sound",
            kind,
            Icon::Sound,
            files,
            sound,
            move |film, to| {
                let to = to.ok_or_else(|| "a sound needs a file".to_owned())?;
                for item in all {
                    with!(film, item, sounds, sound => sound.sound.clone_from(&to));
                }
                Ok(())
            },
        );
        let banked = |film: &Film, item: Item| Some(get(film, item)?.event.is_some());
        self.switches_of(rows, "From a Sound Bank", items, banked, |film, item, on| {
            with!(film, item, sounds, sound => {
                sound.event = on.then(|| sound.event.take().unwrap_or_else(|| "event".to_owned()));
            });
        });
        if is_bank {
            let event = |film: &Film, item: Item| get(film, item)?.event;
            self.texts(rows, "Event", items, event, |film, item, to| {
                with!(film, item, sounds, sound => sound.event = Some(to));
            });
        }
        let names = self.film().names();
        let from = |film: &Film, item: Item| get(film, item)?.from;
        let nobody = Some(EVERYWHERE);
        self.names(
            rows,
            "From",
            (names, nobody),
            items,
            from,
            |film, item, to| {
                with!(film, item, sounds, sound => sound.from = to);
            },
        );
        let volume = |film: &Film, item: Item| Some(get(film, item)?.volume);
        let set =
            |film: &mut Film, item: Item, to| with!(film, item, sounds, sound => sound.volume = to);
        let spec = NumberSpec::percent().range(0.0, 16.0);
        self.numbers(rows, "Volume", (spec, Some(1.0)), items, volume, set);
        self.starts(rows, items);
        let start = |film: &Film, item: Item| Some(get(film, item)?.start);
        let set =
            |film: &mut Film, item: Item, to| with!(film, item, sounds, sound => sound.start = to);
        self.numbers(
            rows,
            "Begins In It At",
            (seconds(0.0), Some(0.0)),
            items,
            start,
            set,
        );
        let ends: Vec<Option<f64>> = items.iter().map(|&item| self.end_of(item)).collect();
        let whole = |film: &Film, item: Item| Some(get(film, item)?.length.is_none());
        let places = items.to_vec();
        self.switches_of(rows, "To Its Own End", items, whole, |film, item, on| {
            let end = places
                .iter()
                .position(|i| *i == item)
                .and_then(|at| ends[at]);
            with!(film, item, sounds, sound => {
                let rest = end.map_or(1.0, |end| (end - f64::from(sound.at)) as f32);
                sound.length = (!on).then_some(sound.length.unwrap_or(rest.max(0.05)));
            });
        });
        if items.iter().all(|item| self.film().length(*item).is_some()) {
            self.lengths(rows, items);
            let fade = |film: &Film, item: Item| Some(get(film, item)?.fade);
            let set = |film: &mut Film, item: Item, to| {
                with!(film, item, sounds, sound => sound.fade = to);
            };
            self.numbers(
                rows,
                "Fades Out In",
                (seconds(0.0), Some(0.1)),
                items,
                fade,
                set,
            );
        }
    }

    fn mark_rows(&mut self, rows: &mut Rows<'_, '_>, items: &[Item]) {
        let get = |film: &Film, item: Item| film.own.marks.get(item.at).cloned();
        self.texts(
            rows,
            "Name",
            items,
            |f, i| Some(get(f, i)?.name),
            |film, item, to| {
                with!(film, item, marks, mark => mark.name = to);
            },
        );
        let names = self.film().names();
        let to = |film: &Film, item: Item| get(film, item)?.to;
        let nobody = Some(NOBODY);
        self.names(
            rows,
            "Also Tells",
            (names, nobody),
            items,
            to,
            |film, item, to| {
                with!(film, item, marks, mark => mark.to = to);
            },
        );
        self.starts(rows, items);
        let always = |film: &Film, item: Item| Some(get(film, item)?.always);
        self.switches_of(
            rows,
            "Also When Skipped",
            items,
            always,
            |film, item, on| {
                with!(film, item, marks, mark => mark.always = on);
            },
        );
    }

    fn line_rows(&mut self, rows: &mut Rows<'_, '_>, items: &[Item], book: Option<&Arc<Book>>) {
        let get = |film: &Film, item: Item| film.own.lines.get(item.at).cloned();
        let text = |film: &Film, item: Item| Some(get(film, item)?.text);
        let set = |film: &mut Film, item: Item, to: String| {
            with!(film, item, lines, line => line.text = to);
        };
        if !self.has_keys(items, text) {
            self.texts(rows, "Text", items, text, set);
        }
        self.keys(rows, "Text Key", items, book, text, set);
        let who = |film: &Film, item: Item| get(film, item)?.who;
        let set = |film: &mut Film, item: Item, to: Option<String>| {
            with!(film, item, lines, line => line.who = to);
        };
        if !self.has_keys(items, who) {
            let names = self.film().names();
            self.names(rows, "Who Says It", (names, Some(NOBODY)), items, who, set);
        }
        self.keys(rows, "Name Key", items, book, who, |film, item, to| {
            set(film, item, Some(to));
        });
        self.starts(rows, items);
        self.lengths(rows, items);
    }

    fn note_rows(&mut self, rows: &mut Rows<'_, '_>, items: &[Item]) {
        let get = |film: &Film, item: Item| film.own.notes.get(item.at).cloned();
        self.texts(
            rows,
            "Text",
            items,
            |f, i| Some(get(f, i)?.text),
            |film, item, to| {
                with!(film, item, notes, note => note.text = to);
            },
        );
        self.starts(rows, items);
        let colored = |film: &Film, item: Item| Some(get(film, item)?.color.is_some());
        self.switches_of(rows, "Own Colour", items, colored, |film, item, on| {
            with!(film, item, notes, note => {
                note.color = on.then(|| note.color.unwrap_or([0.8, 0.5, 0.1]));
            });
        });
        let film = self.document.now();
        let colors = items.iter().map(|&item| get(film, item)?.color);
        if let Some(colors) = colors.collect::<Option<Vec<_>>>() {
            let mut values: Vec<[f32; 4]> =
                colors.iter().map(|&[r, g, b]| [r, g, b, 1.0]).collect();
            let edit = rows.color("Colour", &mut values, ColorSpec::default(), None);
            self.document.apply("Colour", edit, |film| {
                for (item, [r, g, b, _]) in items.iter().zip(values) {
                    with!(film, *item, notes, note => note.color = Some([r, g, b]));
                }
                Ok(())
            });
        }
    }

    // --- Keys --------------------------------------------------------------

    fn key_rows(&mut self, rows: &mut Rows<'_, '_>) {
        let clock = self.times();
        let keys = self.chosen.keys.clone();
        let film = self.document.now();
        let all: Vec<(CurveId, usize, sequence::Key)> = (keys.iter())
            .filter_map(|(id, at)| Some((id, at, *film.curve(id)?.0.get(at)?)))
            .collect();
        let Some(&(first, ..)) = all.first() else {
            return;
        };
        // Times and values of thousands of keys are not worth a list.
        if all.len() <= 500 {
            let mut values: Vec<f64> = all.iter().map(|(.., key)| key.at.into()).collect();
            let edit = rows.number("At", &mut values, seconds(0.0), None);
            self.anew("Move Keys", edit, |film, chosen| {
                let mut times = values.iter();
                chosen.keys = ops::change_keys(film, &chosen.keys, |key| {
                    if let Some(time) = times.next() {
                        key.at = clock.tidy(*time);
                    }
                });
            });
            let film = self.document.now();
            let spec = spec_of(film, first);
            let mut values: Vec<f64> = all.iter().map(|(.., key)| key.value.into()).collect();
            let edit = rows.number("Value", &mut values, spec, None);
            let ids = &keys;
            self.document.apply("Value", edit, |film| {
                let mut values = values.iter();
                ops::each_key(film, ids, |curve, at| {
                    if let Some(value) = values.next() {
                        curve.0[at].value = *value as f32;
                    }
                });
                Ok(())
            });
        }
        let way = |key: &sequence::Key| {
            let way = Way::of(key.ease);
            WAYS.iter().position(|other| *other == way).unwrap_or(0)
        };
        let mut values: Vec<usize> = all.iter().map(|(.., key)| way(key)).collect();
        let edit = rows.choice("Goes On", &mut values, &WAYS.map(Way::name), Some(0));
        self.document.apply("Goes On", edit, |film| {
            ops::set_way(film, &keys, WAYS[values[0]]);
            Ok(())
        });
        let film = self.document.now();
        let free = |(id, at, _): &(CurveId, usize, sequence::Key)| {
            let ease = film.curve(*id)?.0.get(*at)?.ease;
            match ease {
                Ease::Free { arrive, leave } => Some([Some(arrive), Some(leave)]),
                Ease::Into { arrive, .. } => Some([Some(arrive), None]),
                _ => None,
            }
        };
        let handles: Option<Vec<_>> = all.iter().map(free).collect();
        if let Some(handles) = handles.filter(|all| all.len() <= 500) {
            let slope = NumberSpec::default().decimals(0, 3).speed(0.05);
            let reach = NumberSpec::percent().range(0.0, 1.0);
            for (side, slope_name, reach_name) in [
                (0, "Slope Before", "Reach Before"),
                (1, "Slope After", "Reach After"),
            ] {
                let handles: Option<Vec<_>> = handles.iter().map(|pair| pair[side]).collect();
                let Some(handles) = handles else {
                    continue;
                };
                for (is_reach, name, spec) in
                    [(false, slope_name, slope), (true, reach_name, reach)]
                {
                    let of = |handle: &sequence::Handle| match is_reach {
                        true => f64::from(handle.reach),
                        false => f64::from(handle.slope),
                    };
                    let mut values: Vec<f64> = handles.iter().map(of).collect();
                    let edit = rows.number(name, &mut values, spec, None);
                    self.document.apply(name, edit, |film| {
                        let mut values = values.iter();
                        ops::each_key(film, &keys, |curve, at| {
                            let Some(value) = values.next() else {
                                return;
                            };
                            let handle = match &mut curve.0[at].ease {
                                Ease::Free { leave, .. } if side == 1 => Some(leave),
                                ease => ease.arrive_mut(),
                            };
                            if let Some(handle) = handle {
                                match is_reach {
                                    true => handle.reach = *value as f32,
                                    false => handle.slope = *value as f32,
                                }
                            }
                        });
                        Ok(())
                    });
                }
            }
        }
        if all.len() > 1 {
            self.span_rows(rows, &all);
        }
        let past: Vec<CurveId> = keys.curves().map(|(id, _)| id).collect();
        self.past_rows(rows, &past);
    }

    /// The first and the last time and value of several keys, to stretch all of
    /// them.
    fn span_rows(&mut self, rows: &mut Rows<'_, '_>, all: &[(CurveId, usize, sequence::Key)]) {
        let clock = self.times();
        let range = |values: &mut dyn Iterator<Item = f64>| {
            values.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
                (low.min(value), high.max(value))
            })
        };
        let (from, to) = range(&mut all.iter().map(|(.., key)| f64::from(key.at)));
        if to > from {
            let mut values = [[from, to]];
            let edit = rows.between("From and To", &mut values, seconds(0.0), None);
            let [low, high] = values[0];
            self.anew("Stretch Keys", edit, |film, chosen| {
                let Some((from, to)) = chosen.span(film) else {
                    return;
                };
                let (from, to) = (f64::from(from), f64::from(to));
                let by = ((high - low) / (to - from)).max(0.001);
                *chosen = ops::stretch(film, chosen, clock, from, by);
                *chosen = ops::shift(film, chosen, clock, low - from);
            });
        }
        let (from, to) = range(&mut all.iter().map(|(.., key)| f64::from(key.value)));
        if to > from {
            let spec = spec_of(self.document.now(), all[0].0);
            let mut values = [[from, to]];
            let edit = rows.between("Lowest and Highest", &mut values, spec, None);
            let [low, high] = values[0];
            self.anew("Stretch Values", edit, |film, chosen| {
                let keys = chosen.keys.iter();
                let mut values = keys.filter_map(|(id, at)| {
                    film.curve(id)?.0.get(at).map(|key| f64::from(key.value))
                });
                let (from, to) = range(&mut values);
                let by = (high - low) / (to - from);
                ops::reshape(film, &chosen.keys, by, low - from * by);
            });
        }
    }
}
