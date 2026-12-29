//! Properties of the level itself: gravity, wind, sky, sun and fog.

use std::collections::BTreeSet;
use std::f64::consts::FRAC_PI_2;

use foundation::vec::Vec3;
use game_editor::commands::{Step, changes};
use game_editor::session::Session;
use live_link::level_document::{
    Air, AssetKind, Curve, Finish, Fog, Mist, Moon, Sun, WorldSettings,
};
use studio_ui::controls::color::ColorSpec;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{AssetSpec, PropertyGrid, Rows};
use studio_ui::{Edit, Icon, Ui};

use super::{Files, Steps, asset_path, file_row, from_zero, keep, tidy};

struct World<'a> {
    session: &'a mut Session,
    steps: &'a mut Steps,
}

impl World<'_> {
    fn now(&self) -> &WorldSettings {
        &self.session.editor.level().world
    }

    fn apply(&mut self, label: &str, edit: Edit, change: impl FnOnce(&mut WorldSettings)) {
        self.steps.apply(self.session, edit, |session, token| {
            changes::change_world(session, Step::live(label, token), change)
        });
    }

    fn number(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        spec: NumberSpec,
        value: f32,
        set: impl FnOnce(&mut WorldSettings, f32),
    ) {
        let mut number = [tidy(value)];
        let edit = rows.number(name, &mut number, spec, None);
        self.apply(name, edit, |world| set(world, number[0] as f32));
    }

    fn vector(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        spec: NumberSpec,
        value: [f32; 3],
        set: impl FnOnce(&mut WorldSettings, [f32; 3]),
    ) {
        let before = value.map(tidy);
        let mut after = [before];
        let edit = rows.vector(name, &mut after, spec, None);
        self.apply(name, edit, |world| {
            let mut value = value;
            keep(&mut value, before, after[0]);
            set(world, value);
        });
    }

    fn color(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        [r, g, b]: [f32; 3],
        set: impl FnOnce(&mut WorldSettings, [f32; 3]),
    ) {
        // Skies can be brighter than white.
        let spec = ColorSpec {
            alpha: false,
            hdr: true,
        };
        let mut color = [[r, g, b, 1.0]];
        let edit = rows.color(name, &mut color, spec, None);
        let [[r, g, b, _]] = color;
        self.apply(name, edit, |world| set(world, [r, g, b]));
    }
}

pub fn show(ui: &mut Ui, session: &mut Session, steps: &mut Steps, filter: &str, files: &Files) {
    let missing: Vec<String> = (session.problems().into_iter())
        .map(|(name, problem)| format!("{name}: {problem}"))
        .collect();
    let mut world = World { session, steps };
    PropertyGrid::new("Level").filter(filter).show(ui, |rows| {
        if !missing.is_empty() {
            rows.section("Files With Problems", |rows| {
                for problem in &missing {
                    rows.ui().label(problem);
                }
            });
        }
        rows.section("Level", |rows| {
            let mut name = [world.session.editor.level().name.clone()];
            let edit = rows.whole_text("Name", &mut name);
            world.steps.apply(world.session, edit, |session, token| {
                let step = Step::live("Rename Level", token);
                let inputs = [("name", name[0].trim().into())];
                changes::ask(session, "level.rename", inputs, step).map(drop)
            });
            let size = NumberSpec::length().range(1.0, 1e6);
            let now = world.now().size;
            world.vector(rows, "Extent", size, now, |world, to| world.size = to);
            let now = world.now().gravity;
            let pull = NumberSpec::default();
            world.vector(rows, "Gravity", pull, now, |world, to| world.gravity = to);
            let now = world.now().wind;
            let blow = NumberSpec::default();
            world.vector(rows, "Wind", blow, now, |world, to| world.wind = to);
        });
        rows.section("Sky", |rows| sky(rows, &mut world, files));
        rows.section("Sun", |rows| sun(rows, &mut world));
        rows.section("Fog", |rows| fog(rows, &mut world));
        rows.section("Mist", |rows| mist(rows, &mut world));
        rows.section("Look", |rows| look(rows, &mut world));
        rows.section("Finish", |rows| finish(rows, &mut world, files));
        super::navigation::settings(rows, world.session, world.steps);
        rows.section("Files for Scripts", |rows| others(rows, &mut world, files));
    });
}

/// Files that only scripts use, such as menus, effects and sounds that come later. Each has the
/// name that scripts call it by.
fn others(rows: &mut Rows<'_, '_>, world: &mut World<'_>, files: &Files) {
    let all = world.session.other_files().to_vec();
    for file in &all {
        let ending = |path: &str| path.rsplit('/').next().map(str::to_owned);
        let short = ending(&file.path).unwrap_or_default();
        let twice = all
            .iter()
            .filter(|other| ending(&other.path).as_ref() == Some(&short));
        // Two of the same name in different folders.
        let label = if twice.count() > 1 {
            &file.path
        } else {
            &short
        };
        let mut name = file.name.clone();
        let (edit, gone) = rows.removable_text(label, &mut name);
        world.steps.apply(world.session, edit, |session, token| {
            let step = Step::live("Rename File", token);
            let inputs = [
                ("name", file.name.as_str().into()),
                ("to", name.trim().into()),
            ];
            changes::ask(session, "file.rename", inputs, step).map(drop)
        });
        let edit = Edit::instant_if(gone);
        world.steps.apply(world.session, edit, |session, token| {
            let step = Step::live("Remove File", token);
            let inputs = [("name", file.name.as_str().into())];
            changes::ask(session, "file.remove", inputs, step).map(drop)
        });
    }
    let table = &world.session.editor.level().assets;
    let known: BTreeSet<&str> = table.values().map(|asset| asset.path.as_str()).collect();
    let mut available: Vec<&str> = (files.values().flatten().map(String::as_str))
        .filter(|path| !known.contains(path))
        .collect();
    available.sort_unstable();
    let spec = AssetSpec {
        kind: "",
        icon: Icon::Plus,
        available: &available,
    };
    let mut new = [None];
    let edit = rows.asset("Add", &mut new, spec);
    let [Some(path)] = new else {
        return;
    };
    world.steps.apply(world.session, edit, |session, token| {
        let step = Step::live("Add File", token);
        changes::ask(session, "file.add", [("path", path.as_str().into())], step).map(drop)
    });
}

fn strength() -> NumberSpec {
    from_zero(NumberSpec::default())
}

fn sky(rows: &mut Rows<'_, '_>, world: &mut World<'_>, files: &Files) {
    let sky = world.now().sky.clone();
    let mut on = [sky.air.is_some()];
    let edit = rows.toggle("Follows Sun", &mut on, None);
    world.apply("Sky", edit, |world| {
        world.sky.air = on[0].then(Air::default)
    });
    if let Some(now) = sky.air {
        air(rows, world, now);
    } else {
        world.color(rows, "Above", sky.top, |world, to| world.sky.top = to);
        world.color(rows, "Horizon", sky.horizon, |world, to| {
            world.sky.horizon = to;
        });
    }
    world.number(rows, "Light", strength(), sky.ambient, |world, to| {
        world.sky.ambient = to;
    });
    let share = NumberSpec {
        max: 1.0,
        ..strength()
    };
    world.number(rows, "Bounced Light", share, sky.bounce, |world, to| {
        world.sky.bounce = to;
    });
    let share = NumberSpec {
        max: 1.0,
        ..strength()
    };
    world.number(rows, "Mirrors", share, sky.mirrors, |world, to| {
        world.sky.mirrors = to;
    });
    let level = world.session.editor.level();
    let mut picture = [sky.texture.as_ref().map(|name| asset_path(level, name))];
    let edit = file_row(rows, "Panorama", AssetKind::Texture, files, &mut picture);
    world.steps.apply(world.session, edit, |session, token| {
        let [picture] = picture;
        changes::change_world(session, Step::live("Panorama", token), |world| {
            world.sky.texture = picture;
        })
    });
}

/// What the sky is made of when it follows the sun.
fn air(rows: &mut Rows<'_, '_>, world: &mut World<'_>, air: Air) {
    let amount = NumberSpec {
        max: 100.0,
        ..strength()
    };
    let share = NumberSpec {
        max: 1.0,
        ..strength()
    };
    let far = from_zero(NumberSpec::length());
    type Set = fn(&mut Air, f32);
    // The bounds that a level is held to.
    let high = NumberSpec::length().range(100.0, 10_000.0);
    let numbers: [(&str, NumberSpec, f32, Set); 8] = [
        ("Dust", amount, air.dust, |air, to| air.dust = to),
        ("Air", amount, air.density, |air, to| air.density = to),
        ("Clouds", share, air.clouds, |air, to| air.clouds = to),
        ("Clouds From", high, air.clouds_from, |air, to| {
            air.clouds_from = to;
        }),
        ("Height of Clouds", high, air.clouds_high, |air, to| {
            air.clouds_high = to;
        }),
        ("Clouds of Ice", share, air.ice, |air, to| air.ice = to),
        ("Above the Sea", far, air.above, |air, to| air.above = to),
        ("Stars", strength(), air.stars, |air, to| air.stars = to),
    ];
    for (name, spec, value, set) in numbers {
        world.number(rows, name, spec, value, |world, to| {
            if let Some(air) = &mut world.sky.air {
                set(air, to);
            }
        });
    }
    world.color(rows, "Land Around", air.land, |world, to| {
        if let Some(air) = &mut world.sky.air {
            air.land = to;
        }
    });
    moon(rows, world, air.moon);
}

/// It is always there in a sky that follows the sun, though a full one only shows at night.
fn moon(rows: &mut Rows<'_, '_>, world: &mut World<'_>, moon: Moon) {
    fn set(world: &mut WorldSettings, change: impl FnOnce(&mut Moon)) {
        if let Some(air) = &mut world.sky.air {
            change(&mut air.moon);
        }
    }
    let light = NumberSpec {
        max: Moon::MOST_LIGHT.into(),
        ..strength()
    };
    world.number(rows, "Moonlight", light, moon.light, |world, to| {
        set(world, |moon| moon.light = to);
    });
    if moon.light <= 0.0 {
        return;
    }
    let day = NumberSpec::default()
        .range(0.0, Moon::MONTH.into())
        .speed(0.05);
    world.number(rows, "Day of the Moon", day, moon.day, |world, to| {
        set(world, |moon| moon.day = to);
    });
    let mut full = [moon.full];
    let edit = rows.toggle("Always Full", &mut full, None);
    world.apply("Always Full", edit, |world| {
        set(world, |moon| moon.full = full[0]);
    });
    let mut own = [moon.from.is_some()];
    let edit = rows.toggle("Own Place of the Moon", &mut own, None);
    world.apply("Place of the Moon", edit, |world| {
        // It starts where it stood.
        let sun = world
            .sun
            .as_ref()
            .map_or(Vec3::Y * -1.0, |sun| Vec3::from_array(sun.direction) * -1.0);
        set(world, |moon| {
            moon.from = own[0].then(|| Moon::toward(moon.day, sun).to_array());
        });
    });
    if let Some(from) = moon.from {
        let (height, side) = sky_angles(from.map(|v| -v));
        let mut angles = [[height], [side]];
        let limits = NumberSpec::angle().range(-FRAC_PI_2, FRAC_PI_2);
        let up = rows.number("Height of the Moon", &mut angles[0], limits, None);
        let around = rows.number("Moon From", &mut angles[1], NumberSpec::angle(), None);
        world.apply("Place of the Moon", up | around, |world| {
            let from = shining_from(angles[0][0], angles[1][0]).map(|v| -v);
            set(world, |moon| moon.from = Some(from));
        });
    }
    let [least, most] = Moon::SIZES.map(f64::from);
    let size = NumberSpec::default().range(least, most).speed(0.01);
    world.number(rows, "Size of the Moon", size, moon.size, |world, to| {
        set(world, |moon| moon.size = to);
    });
    world.color(rows, "Color of the Moon", moon.color, |world, to| {
        set(world, |moon| moon.color = to);
    });
}

fn sun(rows: &mut Rows<'_, '_>, world: &mut World<'_>) {
    let mut on = [world.now().sun.is_some()];
    let edit = rows.toggle("Shines", &mut on, None);
    world.apply("Sun", edit, |world| world.sun = on[0].then(Sun::default));
    let Some(sun) = world.now().sun.clone() else {
        return;
    };
    // Which way it shines, as two angles that people know from the sky.
    let (height, from) = sky_angles(sun.direction);
    let mut angles = [[height], [from]];
    let limits = NumberSpec::angle().range(-FRAC_PI_2, FRAC_PI_2);
    let up = rows.number("Height", &mut angles[0], limits, None);
    let around = rows.number("From", &mut angles[1], NumberSpec::angle(), None);
    world.apply("Sun Direction", up | around, |world| {
        if let Some(sun) = &mut world.sun {
            sun.direction = shining_from(angles[0][0], angles[1][0]);
        }
    });
    world.color(rows, "Color", sun.color, |world, to| {
        if let Some(sun) = &mut world.sun {
            sun.color = to;
        }
    });
    world.number(rows, "Strength", strength(), sun.intensity, |world, to| {
        if let Some(sun) = &mut world.sun {
            sun.intensity = to;
        }
    });
    let mut shadows = [sun.shadows];
    let edit = rows.toggle("Shadows", &mut shadows, None);
    world.apply("Sun Shadows", edit, |world| {
        if let Some(sun) = &mut world.sun {
            sun.shadows = shadows[0];
        }
    });
}

/// Height above the horizon and the side it stands on, in radians, for light
/// that travels along `direction`.
fn sky_angles(direction: [f32; 3]) -> (f64, f64) {
    let [x, y, z] = direction.map(f64::from);
    ((-y).atan2(x.hypot(z)), (-x).atan2(-z))
}

/// The opposite of [`sky_angles`].
fn shining_from(height: f64, side: f64) -> [f32; 3] {
    // Straight above still remembers the side it came from.
    let level = height.cos().max(1e-4);
    [-side.sin() * level, -height.sin(), -side.cos() * level].map(|v| v as f32)
}

fn fog(rows: &mut Rows<'_, '_>, world: &mut World<'_>) {
    let mut on = [world.now().fog.is_some()];
    let edit = rows.toggle("Covers", &mut on, None);
    world.apply("Fog", edit, |world| {
        world.fog = on[0].then_some(Fog {
            color: world.sky.horizon,
            density: 0.01,
            start: 10.0,
        });
    });
    let Some(fog) = world.now().fog.clone() else {
        return;
    };
    world.color(rows, "Color", fog.color, |world, to| {
        if let Some(fog) = &mut world.fog {
            fog.color = to;
        }
    });
    let thin = strength().speed(0.0002).decimals(0, 4);
    world.number(rows, "Density", thin, fog.density, |world, to| {
        if let Some(fog) = &mut world.fog {
            fog.density = to;
        }
    });
    let far = from_zero(NumberSpec::length());
    world.number(rows, "Begins at", far, fog.start, |world, to| {
        if let Some(fog) = &mut world.fog {
            fog.start = to;
        }
    });
}

/// How light becomes colours on the screen.
fn look(rows: &mut Rows<'_, '_>, world: &mut World<'_>) {
    let look = world.now().look;
    let mut curve = [(Curve::ALL.iter())
        .position(|(curve, _)| *curve == look.curve)
        .unwrap_or(0)];
    let names = ["Neutral", "Film", "Natural"];
    let edit = rows.choice("Colors", &mut curve, &names, None);
    world.apply("Colors", edit, |world| {
        world.look.curve = Curve::ALL[curve[0]].0;
    });
    let share = NumberSpec {
        max: 1.0,
        ..strength()
    };
    let stops = NumberSpec::default().range(-16.0, 16.0);
    world.number(rows, "Exposure", stops, look.exposure, |world, to| {
        world.look.exposure = to;
    });
    let kelvin = NumberSpec::default().range(1700.0, 20_000.0);
    world.number(rows, "White (K)", kelvin, look.white, |world, to| {
        world.look.white = to;
    });
    world.number(rows, "Eyes Adapt", share, look.adapt, |world, to| {
        world.look.adapt = to;
    });
    if look.adapt > 0.0 {
        let [mut down, mut up] = look.stops.map(|v| [tidy(v)]);
        let edit = rows.number(
            "Stops Down",
            &mut down,
            NumberSpec::default().range(-16.0, 0.0),
            None,
        ) | rows.number(
            "Stops Up",
            &mut up,
            NumberSpec::default().range(0.0, 16.0),
            None,
        );
        world.apply("Stops", edit, |world| {
            world.look.stops = [down[0] as f32, up[0] as f32];
        });
    }
    world.number(rows, "Even Out Dark", share, look.even[0], |world, to| {
        world.look.even[0] = to;
    });
    world.number(rows, "Even Out Bright", share, look.even[1], |world, to| {
        world.look.even[1] = to;
    });
}

pub(super) fn finish_label(name: &str) -> &'static str {
    match name {
        "table" => "Colors of the Table",
        "fringe" => "Color Fringes",
        "shutter" => "Motion Blur",
        "dark" => "Dark Parts",
        "middle" => "Middle Parts",
        "bright" => "Bright Parts",
        "exposure" => "Exposure",
        "saturation" => "Saturation",
        "contrast" => "Contrast",
        "bloom" => "Bloom",
        "vignette" => "Dark Corners",
        "warmth" => "Warmth",
        "tint" => "Tint",
        _ => "Grain",
    }
}

/// What is done to the picture at the end.
fn finish(rows: &mut Rows<'_, '_>, world: &mut World<'_>, files: &Files) {
    let mut now = world.now().finish;
    let has_table = world.now().color_table.is_some();
    let numbers = now
        .numbers()
        .map(|(name, value, range)| (name, *value, range));
    for (at, (name, value, [least, most])) in numbers.into_iter().enumerate() {
        if name == "table" && !has_table {
            continue;
        }
        let spec = NumberSpec::default()
            .range(least.into(), most.into())
            .speed(0.01);
        world.number(rows, finish_label(name), spec, value, |world, to| {
            *world.finish.numbers()[at].1 = to;
        });
    }
    let colors = now.colors().map(|(name, color)| (name, *color));
    for (at, (name, color)) in colors.into_iter().enumerate() {
        world.color(rows, finish_label(name), color, |world, to| {
            *world.finish.colors()[at].1 = to.map(|part| part.min(Finish::MOST_COLOR));
        });
    }
    let level = world.session.editor.level();
    let mut table = [(level.world.color_table.as_ref()).map(|name| asset_path(level, name))];
    let edit = file_row(
        rows,
        "Color Table",
        AssetKind::ColorTable,
        files,
        &mut table,
    );
    world.steps.apply(world.session, edit, |session, token| {
        let [table] = table;
        changes::change_world(session, Step::live("Color Table", token), |world| {
            world.color_table = table;
        })
    });
}

/// Light that can be seen in the air.
fn mist(rows: &mut Rows<'_, '_>, world: &mut World<'_>) {
    let mut on = [world.now().mist.is_some()];
    let edit = rows.toggle("In the Air", &mut on, None);
    world.apply("Mist", edit, |world| {
        world.mist = on[0].then(Mist::default);
    });
    let Some(mist) = world.now().mist.clone() else {
        return;
    };
    let mut number = |rows: &mut Rows<'_, '_>, label, spec, value, set: fn(&mut Mist, f32)| {
        world.number(rows, label, spec, value, |world, to| {
            if let Some(mist) = &mut world.mist {
                set(mist, to);
            }
        });
    };
    let thin = strength().speed(0.0002).decimals(0, 4);
    number(rows, "Density", thin, mist.density, |mist, to| {
        mist.density = to;
    });
    let high = from_zero(NumberSpec::length());
    number(rows, "Thins over", high, mist.height, |mist, to| {
        mist.height = to;
    });
    number(
        rows,
        "Floor",
        NumberSpec::length(),
        mist.floor,
        |mist, to| {
            mist.floor = to;
        },
    );
    let share = NumberSpec {
        max: 0.95,
        ..strength()
    };
    number(rows, "Shines Through", share, mist.forward, |mist, to| {
        mist.forward = to;
    });
    world.color(rows, "Color", mist.color, |world, to| {
        if let Some(mist) = &mut world.mist {
            mist.color = to;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sun_comes_back_to_where_it_was_put() {
        for height in [-80f64, -10.0, 0.0, 35.0, 90.0] {
            for side in [-170f64, -45.0, 0.0, 60.0, 180.0] {
                let direction = shining_from(height.to_radians(), side.to_radians());
                let (up, from) = sky_angles(direction);
                assert!((up.to_degrees() - height).abs() < 0.01, "{height} {side}");
                let off = (from.to_degrees() - side).rem_euclid(360.0);
                assert!(off.min(360.0 - off) < 0.05, "{height} {side}: {from}");
            }
        }
    }
}
