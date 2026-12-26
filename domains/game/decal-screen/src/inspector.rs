//! The properties of a decal.

use asset_db::catalog::{relative_uri, resolve_uri};
use decals::{DecalDef, MAX_MARKS};
use live_link::level_document::AssetKind;
use studio_ui::controls::color::ColorSpec;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{AssetSpec, PropertyGrid, Rows};
use studio_ui::units::Unit;
use studio_ui::{Icon, Palette, RichText, ScrollArea, Ui};

use crate::Document;

type Field<T> = fn(&mut DecalDef) -> &mut T;

fn share(most: f64) -> NumberSpec {
    NumberSpec::percent().range(0.0, most)
}

fn metres() -> NumberSpec {
    let spec = NumberSpec::default().range(0.001, 1000.0).decimals(0, 3);
    spec.unit(Unit::LENGTH)
}

fn seconds(most: f64) -> NumberSpec {
    let spec = NumberSpec::default().range(0.0, most).decimals(0, 2);
    spec.unit(Unit::TIME)
}

/// The shortest number that is the same `f32`.
fn tidy(value: f32) -> f64 {
    value.to_string().parse().unwrap_or(f64::from(value))
}

struct Work<'a> {
    document: &'a mut Document,
    pictures: &'a [String],
    now: DecalDef,
    usual: DecalDef,
}

impl Work<'_> {
    fn number(&mut self, rows: &mut Rows<'_, '_>, name: &str, spec: NumberSpec, get: Field<f32>) {
        let (now, usual) = (*get(&mut self.now), *get(&mut self.usual));
        let set = |decal: &mut DecalDef, to| *get(decal) = to as f32;
        let usual = Some(tidy(usual));
        self.document
            .number(rows, name, spec, usual, tidy(now), set);
    }

    fn whole(&mut self, rows: &mut Rows<'_, '_>, name: &str, most: u32, get: Field<u32>) {
        let (now, usual) = (*get(&mut self.now), *get(&mut self.usual));
        let spec = NumberSpec::whole().range(1.0, f64::from(most));
        let set = |decal: &mut DecalDef, to: f64| *get(decal) = to.round() as u32;
        self.document
            .number(rows, name, spec, Some(usual.into()), now.into(), set);
    }

    fn toggle(&mut self, rows: &mut Rows<'_, '_>, name: &str, get: Field<bool>) {
        let now = *get(&mut self.now);
        self.document
            .toggle(rows, name, now, |decal, to| *get(decal) = to);
    }

    /// A slot for a picture. The file says where it is from its own folder.
    fn picture(&mut self, rows: &mut Rows<'_, '_>, name: &str, get: Field<Option<String>>) {
        let path = self.document.path();
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let folder = folder.to_owned();
        let files: Vec<&str> = self.pictures.iter().map(String::as_str).collect();
        let spec = AssetSpec {
            kind: AssetKind::Texture.as_str(),
            icon: Icon::Image,
            available: &files,
        };
        let shown = get(&mut self.now).as_ref().map(|file| {
            // Something outside the project shows as it is written.
            resolve_uri(&folder, file).unwrap_or_else(|| file.clone())
        });
        self.document
            .file(rows, name, spec, shown.as_deref(), |decal, to| {
                *get(decal) = to.map(|path| relative_uri(&folder, &path));
                Ok(())
            });
    }
}

fn note(rows: &mut Rows<'_, '_>, text: &str) {
    let ui = rows.ui();
    let weak = Palette::of(ui).text_weak;
    ui.label(RichText::new(text).color(weak));
}

pub fn show(ui: &mut Ui, document: &mut Document, pictures: &[String]) {
    let mut work = Work {
        now: document.now().clone(),
        usual: DecalDef::default(),
        document,
        pictures,
    };
    ScrollArea::vertical()
        .id_salt("decal properties")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            PropertyGrid::new("Properties").show(ui, |rows| all(rows, &mut work));
        });
}

fn all(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    rows.section("Pictures", |rows| {
        work.picture(rows, "Colour picture", |d| &mut d.color);
        work.picture(rows, "Normals", |d| &mut d.normal);
        work.picture(rows, "Surface", |d| &mut d.surface);
        work.picture(rows, "Glow picture", |d| &mut d.glow);
        work.whole(rows, "Columns", 64, |d| &mut d.grid[0]);
        work.whole(rows, "Rows", 64, |d| &mut d.grid[1]);
        if work.now.pictures_in_file() > 1 {
            note(rows, "Each mark takes one of the pictures.");
        }
    });
    rows.section("Size", |rows| {
        work.number(rows, "Width", metres(), |d| &mut d.size[0]);
        work.number(rows, "Height", metres(), |d| &mut d.size[1]);
        work.number(rows, "Differs by", share(0.9), |d| &mut d.size_spread);
        work.toggle(rows, "Turned at random", |d| &mut d.turned);
        work.number(rows, "Depth", metres(), |d| &mut d.depth);
        let repeat = metres().range(0.01, 1000.0);
        work.number(rows, "Track repeats", repeat, |d| &mut d.repeat);
    });
    rows.section("Look", |rows| {
        let [r, g, b] = work.now.tint;
        let mut values = [[r, g, b, 1.0]];
        let edit = rows.color("Tint", &mut values, ColorSpec::default(), Some([1.0; 4]));
        let [[r, g, b, _]] = values;
        work.document.apply("Tint", edit, |decal| {
            decal.tint = [r, g, b].map(|part| part.clamp(0.0, 1.0));
            Ok(())
        });
        work.number(rows, "Opacity", share(1.0), |d| &mut d.opacity);
        work.number(rows, "Metal", share(1.0), |d| &mut d.metallic);
        work.number(rows, "Roughness", share(1.0), |d| &mut d.roughness);
        work.number(rows, "Relief", share(8.0), |d| &mut d.relief);
        let strong = NumberSpec::default().range(0.0, 1000.0).decimals(0, 2);
        work.number(rows, "Glow", strong, |d| &mut d.glow_strength);
        let mut values = [work.now.order.into()];
        let spec = NumberSpec::whole().range(-1000.0, 1000.0);
        let edit = rows.number("On top of others", &mut values, spec, Some(0.0));
        work.document.apply("On top of others", edit, |decal| {
            decal.order = values[0].round() as i32;
            Ok(())
        });
    });
    rows.section("Where", |rows| {
        work.toggle(rows, "On the world", |d| &mut d.on.world);
        work.toggle(rows, "On characters", |d| &mut d.on.characters);
        work.toggle(rows, "On vehicles", |d| &mut d.on.vehicles);
        let turn = NumberSpec::default().range(0.0, 90.0).decimals(0, 1);
        let mut values = [work.now.angle_fade.map(tidy)];
        let edit = rows.between(
            "Fades on slopes",
            &mut values,
            turn.unit(Unit::DEGREES),
            Some([60.0, 80.0]),
        );
        work.document.apply("Fades on slopes", edit, |decal| {
            decal.angle_fade = values[0].map(|angle| angle as f32);
            Ok(())
        });
        work.number(rows, "Soft ends", share(0.5), |d| &mut d.end_fade);
    });
    rows.section("Time", |rows| {
        work.number(rows, "Stays", seconds(86_400.0), |d| &mut d.seconds);
        if work.now.seconds == 0.0 {
            note(rows, "0 is for ever.");
        }
        work.number(rows, "Fades in", seconds(3600.0), |d| &mut d.fade);
        work.whole(rows, "At most", MAX_MARKS, |d| &mut d.most);
    });
}
