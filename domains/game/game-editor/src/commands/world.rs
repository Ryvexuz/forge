//! The world of a level and its ground, described like the parts of objects.

use live_link::level_document::{
    Air, AssetKind, Curve, Fog, GroundLayer, Look, MIN_CELL, MIN_NAV_CELL, Mist, Moon, NavSize,
    Parts, Plant, Sky, Sun, Trunk, Value, WorldSettings,
};
use reflect::desc::Kind;

use super::fields::{Fields, SMALL, describe, of};
use super::parts::finish;
use crate::level_edit::WALKER_SIZE;

const COLOR: &str = "linear red, green, blue";

pub fn kind() -> Kind {
    describe("World", WorldSettings::default(), world)
}

pub fn world(f: &mut Fields<'_>, w: &mut WorldSettings) {
    let help = "Width, height and depth of where things can be, around the middle of the level.";
    f.numbers(of("size", help).unit("m").least(SMALL), &mut w.size);
    f.numbers(of("gravity", "").unit("m/s²"), &mut w.gravity);
    f.numbers(
        of("wind", "It carries smoke along and moves plants.").unit("m/s"),
        &mut w.wind,
    );
    f.group(of("sky", ""), "Sky", &mut w.sky, sky);
    let help = "Without one it is night.";
    f.part(
        of("sun", help),
        "Sun",
        &mut w.sun,
        Sun::default,
        |f, sun| {
            let help = "The way its light travels.";
            f.numbers(of("direction", help), &mut sun.direction);
            f.numbers(of("color", "").unit(COLOR).least(0.0), &mut sun.color);
            f.number(of("intensity", "").least(0.0), &mut sun.intensity);
            f.flag(of("shadows", ""), &mut sun.shadows);
        },
    );
    let horizon = w.sky.horizon;
    let fog = || Fog {
        color: horizon,
        density: 0.01,
        start: 10.0,
    };
    f.part(
        of("fog", "It covers what is far away."),
        "Fog",
        &mut w.fog,
        fog,
        |f, fog| {
            f.numbers(of("color", "").unit(COLOR).least(0.0), &mut fog.color);
            f.number(
                of("density", "How much light is lost in a metre.").least(0.0),
                &mut fog.density,
            );
            f.number(
                of("start", "Where it begins.").unit("m").least(0.0),
                &mut fog.start,
            );
        },
    );
    let help = "Fine drops in the air, in which light can be seen on its way.";
    f.part(
        of("mist", help),
        "Mist",
        &mut w.mist,
        Mist::default,
        |f, mist| {
            let help = "How much light is lost in a metre at the floor.";
            f.number(of("density", help).least(0.0), &mut mist.density);
            let help = "Above the floor, where a third is left. 0 is the same everywhere.";
            f.number(of("height", help).unit("m").least(0.0), &mut mist.height);
            f.number(of("floor", "").unit("m"), &mut mist.floor);
            f.numbers(of("color", "").unit(COLOR).least(0.0), &mut mist.color);
            let help = "How much of the light goes on the way it came.";
            f.number(of("forward", help).range(-0.95, 0.95), &mut mist.forward);
        },
    );
    f.group(
        of("look", "How light becomes a colour on the screen."),
        "Look",
        &mut w.look,
        look,
    );
    let help = "What is done to pictures at the end. Zones can have their own.";
    f.group(of("finish", help), "Finish", &mut w.finish, finish);
    let help = "Colours for `table` of the finish.";
    f.maybe_file(
        of("color_table", help),
        AssetKind::ColorTable,
        &mut w.color_table,
    );
    let help = "The level is loaded piece by piece. Without it all of it is there.";
    let usual = || Parts::new(32.0);
    f.part(
        of("parts", help),
        "WorldParts",
        &mut w.parts,
        usual,
        |f, parts| {
            let help = "Side of a piece.";
            f.number(
                of("cell", help).unit("m").least(MIN_CELL.into()),
                &mut parts.cell,
            );
            let help = "What is loaded around a player, at least half a piece and at most 32.";
            f.number(of("reach", help).unit("m").least(SMALL), &mut parts.reach);
            let help = "Simple stand-ins are drawn up to here. 0 draws none.";
            f.number(of("far", help).unit("m").least(0.0), &mut parts.far);
            let help =
                "What nothing uses at the moment stays until all of it needs more than this.";
            f.whole(
                of("memory", help).unit("MiB").range(0.0, u32::MAX.into()),
                &mut parts.memory,
            );
        },
    );
    f.map(
        of(
            "layers",
            "Groups of objects that scripts switch on and off.",
        ),
        "WorldLayer",
        of("name", ""),
        &mut w.layers,
        || true,
        |f, on| f.flag(of("on", "Whether it is there from the start."), on),
    );
    let help = "What changes in the level is kept in the saved game.";
    f.flag(of("remember", help), &mut w.remember);
    let help = "The sizes that walkers can have. The first is the one of those that name none.";
    f.list(
        of("navigation", help),
        "NavSize",
        &mut w.navigation,
        || WALKER_SIZE,
        size,
    );
    f.map(
        of(
            "nav_areas",
            "What a metre costs in parts of the ground. Others cost 1.",
        ),
        "NavArea",
        of("name", ""),
        &mut w.nav_areas,
        || 1.0,
        |f, cost| f.number(of("cost", "").range(1.0, 1000.0), cost),
    );
    f.map(
        of("properties", "Values that scripts and tools can read."),
        "Property",
        of("name", ""),
        &mut w.properties,
        || Value::Number(0.0),
        |f, value| f.any(value),
    );
}

fn sky(f: &mut Fields<'_>, sky: &mut Sky) {
    let color = |name, help| of(name, help).unit(COLOR).least(0.0);
    f.numbers(
        color("top", "Straight above, if there is no `air`."),
        &mut sky.top,
    );
    f.numbers(color("horizon", "If there is no `air`."), &mut sky.horizon);
    let help = "How strong the light of the sky itself is.";
    f.number(of("ambient", help).least(0.0), &mut sky.ambient);
    let help = "A panorama, instead of all colours.";
    f.maybe_file(of("texture", help), AssetKind::Texture, &mut sky.texture);
    let help = "The colours follow from where the sun stands.";
    f.part(
        of("air", help),
        "Air",
        &mut sky.air,
        Air::default,
        |f, air| {
            let help = "Dust and moisture: 1 on a clear day, 10 is hazy.";
            f.number(of("dust", help).range(0.0, 100.0), &mut air.dust);
            f.number(
                of("density", "1 is as on Earth.").range(0.0, 100.0),
                &mut air.density,
            );
            let help = "How much of the sky is behind clouds.";
            f.number(of("clouds", help).range(0.0, 1.0), &mut air.clouds);
            let high = |name, help| of(name, help).unit("m").range(100.0, 10_000.0);
            f.number(
                high("clouds_from", "Where they begin."),
                &mut air.clouds_from,
            );
            f.number(
                high("clouds_high", "From there to their top."),
                &mut air.clouds_high,
            );
            let help = "How much of the sky has thin clouds of ice, far above the others: 0.2 are single \
                        threads, 1 is a veil.";
            f.number(of("ice", help).range(0.0, 1.0), &mut air.ice);
            let help = "From the sea to the height zero of the level.";
            f.number(
                of("above", help).unit("m").range(0.0, 50_000.0),
                &mut air.above,
            );
            f.number(
                of("stars", "How bright they are at night.").least(0.0),
                &mut air.stars,
            );
            let help = "How much of each colour the land around sends back.";
            f.numbers(of("land", help).unit(COLOR).range(0.0, 1.0), &mut air.land);
            let help = "It shines at night. By itself it is a full one across from the sun.";
            f.group(of("moon", help), "Moon", &mut air.moon, moon);
        },
    );
    let help = "How much light surfaces pass on to others.";
    f.number(of("bounce", help).range(0.0, 1.0), &mut sky.bounce);
    let help = "How much of what stands around smooth surfaces mirror.";
    f.number(of("mirrors", help).range(0.0, 1.0), &mut sky.mirrors);
}

fn moon(f: &mut Fields<'_>, moon: &mut Moon) {
    let help = "Of the month: 0 is a new moon, 7.4 a half one that stands high at sunset, 14.8 a full \
                one that rises then, and 22.1 a half one that rises at midnight.";
    f.number(
        of("day", help).range(0.0, Moon::MONTH.into()),
        &mut moon.day,
    );
    let help = "How strong its light is. There is no moon at 0.";
    f.number(
        of("light", help).range(0.0, Moon::MOST_LIGHT.into()),
        &mut moon.light,
    );
    let help = "The way to it, instead of the one that follows from the day and the sun.";
    f.maybe_numbers(of("from", help), &mut moon.from);
    f.numbers(
        of("color", "Of its light.").unit(COLOR).least(0.0),
        &mut moon.color,
    );
    let [least, most] = Moon::SIZES.map(f64::from);
    let help = "How wide it is in the sky. The real one has 0.53.";
    f.number(
        of("size", help).unit("degrees").range(least, most),
        &mut moon.size,
    );
    let help = "It is full wherever it stands.";
    f.flag(of("full", help), &mut moon.full);
}

fn look(f: &mut Fields<'_>, look: &mut Look) {
    let mut curve = (Curve::ALL.iter())
        .find(|(curve, _)| *curve == look.curve)
        .map_or("neutral", |(_, word)| word);
    let help = "`neutral` keeps colours, `film` is soft in bright parts, and `natural` keeps the \
                colour of what is bright.";
    let words = Curve::ALL.map(|(_, word)| word);
    f.choice(of("curve", help), "LookCurve", &words, &mut curve);
    if let Some((new, _)) = Curve::ALL.iter().find(|(_, word)| *word == curve) {
        look.curve = *new;
    }
    let help = "How far eyes get used to the dark and to the light.";
    f.number(of("adapt", help).range(0.0, 1.0), &mut look.adapt);
    let help = "How many stops they go down, which is below zero, and up.";
    f.numbers(of("stops", help).range(-16.0, 16.0), &mut look.stops);
    let help = "How far dark and bright parts of a picture go to its middle.";
    f.numbers(of("even", help).range(0.0, 1.0), &mut look.even);
}

fn size(f: &mut Fields<'_>, size: &mut NavSize) {
    f.maybe_text(of("name", "Only the first can go without."), &mut size.name);
    let least = f64::from(MIN_NAV_CELL);
    f.number(
        of("radius", "").unit("m").range(least, 10.0),
        &mut size.radius,
    );
    f.number(
        of("height", "").unit("m").range(0.1, 100.0),
        &mut size.height,
    );
    let help = "The highest step it walks up.";
    f.number(
        of("climb", help).unit("m").range(0.0, 100.0),
        &mut size.climb,
    );
    let help = "The steepest ground it walks on.";
    f.number(
        of("slope", help).unit("degrees").range(0.0, 89.0),
        &mut size.slope,
    );
    let help = "Width of the squares that the ground is measured in.";
    f.maybe_number(of("cell", help).unit("m").range(least, 1.0), &mut size.cell);
}

/// A material of the ground. Its name is the business of the command.
pub fn layer(f: &mut Fields<'_>, layer: &mut GroundLayer) {
    f.maybe_file(of("texture", ""), AssetKind::Texture, &mut layer.texture);
    f.maybe_file(of("normal", ""), AssetKind::Texture, &mut layer.normal);
    let help = "It takes the place of the two pictures and of the roughness.";
    f.maybe_file(
        of("material", help),
        AssetKind::Material,
        &mut layer.material,
    );
    f.number(
        of("tile", "What the picture covers.")
            .unit("m")
            .least(SMALL),
        &mut layer.tile,
    );
    f.numbers(of("color", "").unit(COLOR).least(0.0), &mut layer.color);
    let help = "0 is a mirror, 1 is chalk.";
    f.number(of("roughness", help).range(0.0, 1.0), &mut layer.roughness);
    f.number(of("friction", "").least(0.0), &mut layer.friction);
    let help = "0 stops dead, 1 throws back at full speed.";
    f.number(of("bounce", help).range(0.0, 1.0), &mut layer.bounce);
    let help = "How well tyres hold on it. Without it, by the friction.";
    f.maybe_number(of("grip", help).least(0.0), &mut layer.grip);
    f.maybe_file(
        of("step", "Of a foot, for scripts."),
        AssetKind::Sound,
        &mut layer.step,
    );
    f.maybe_file(
        of("hit", "Of what hits it, for scripts."),
        AssetKind::Sound,
        &mut layer.hit,
    );
    f.maybe_file(
        of("dust", "What flies up, for scripts."),
        AssetKind::Effect,
        &mut layer.dust,
    );
}

pub fn layer_kind() -> Kind {
    describe("GroundLayer", GroundLayer::new("layer"), layer)
}

/// What grows on the ground. Its name is the business of the command.
pub fn plant(f: &mut Fields<'_>, plant: &mut Plant) {
    let help = "Without one these are blades of grass. It wears the materials in its own file.";
    f.maybe_file(of("model", help), AssetKind::Model, &mut plant.model);
    // Things have this word, so one tries it.
    let mut material = None;
    let help = "Not for plants, which wear the materials in the file of their model.";
    f.maybe_text(of("material", help), &mut material);
    if material.is_some() {
        f.fail(Plant::NO_MATERIAL);
    }
    f.maybe_text(
        of("on", "The layer of the ground it grows on."),
        &mut plant.on,
    );
    let help = "Between two of them, where they are closest.";
    f.number(of("every", help).unit("m").least(0.05), &mut plant.every);
    let help = "Smallest and largest: metres for blades, and times the size of a model.";
    f.numbers(of("size", help).least(SMALL), &mut plant.size);
    let help = "How steep the ground is where it grows, from and to.";
    f.numbers(
        of("slope", help).unit("degrees").range(0.0, 90.0),
        &mut plant.slope,
    );
    let help = "How high the ground is where it grows, from and to.";
    f.maybe_numbers(of("heights", help).unit("m"), &mut plant.heights);
    let help = "How large the groups are that it grows in.";
    f.number(of("groups", help).unit("m").least(0.0), &mut plant.groups);
    let help = "How much of the ground the groups leave empty.";
    f.number(of("gaps", help).range(0.0, 1.0), &mut plant.gaps);
    let help = "0 stands upright, 1 stands square to the ground.";
    f.number(of("leans", help).range(0.0, 1.0), &mut plant.leans);
    f.number(
        of("sink", "How deep it stands.").unit("m").least(0.0),
        &mut plant.sink,
    );
    let help = "Of the tips of blades, or times the colours of a model.";
    f.numbers(of("color", help).unit(COLOR).least(0.0), &mut plant.color);
    let help = "How much darker some are than others.";
    f.number(of("varied", help).range(0.0, 1.0), &mut plant.varied);
    f.number(
        of("sway", "How far the wind moves it.").least(0.0),
        &mut plant.sway,
    );
    let help = "How far away the last ones are, at most 1000 times `every`.";
    f.number(of("reach", help).unit("m").least(SMALL), &mut plant.reach);
    f.flag(of("shadows", ""), &mut plant.shadows);
    let help = "What things run into. Such plants are half a metre apart or more.";
    let trunk = || Trunk {
        radius: 0.25,
        height: 3.0,
    };
    f.part(
        of("solid", help),
        "Trunk",
        &mut plant.solid,
        trunk,
        |f, trunk| {
            f.number(of("radius", "").unit("m").least(SMALL), &mut trunk.radius);
            f.number(of("height", "").unit("m").least(SMALL), &mut trunk.height);
        },
    );
}

pub fn plant_kind() -> Kind {
    describe("Plant", Plant::blades("plant"), plant)
}
