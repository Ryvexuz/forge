//! What objects are made of, one description for each part. The words are those of the level file.

use live_link::level_document::{
    Animation, AssetKind, AtEnd, BallLimits, Bend, Body, BreakPattern, Breakable, Camera, Collider,
    Components, Decal, Drive, Effect, Falling, Finish, FinishZone, Grip, Guide, Held, InRow, Joint,
    JointKind, Lies, Light, LightKind, MAX_BREAK_AGAIN, MAX_BREAK_PIECES, Model, NavLink,
    NavVolume, Path, PathPoint, PathRow, ReverbZone, RideTurn, Rides, Road, RoadSurface, Script,
    Senses, Sequence, Shape, Solid, Sound, Value, Vehicle, Walker, Water, WaterKind, Waves, Wheel,
    ZoneShape,
};
use reflect::desc::Kind;

use super::fields::{Fields, SMALL, describe, of};
use crate::level_edit::{new_link, new_volume};

/// All parts of an object, as commands take and give them.
pub fn kind() -> Kind {
    describe("Parts", Components::default(), parts)
}

pub fn parts(f: &mut Fields<'_>, c: &mut Components) {
    model(f, c);
    collider(f, c);
    falling(f, c);
    breakable(f, c);
    light(f, c);
    effect(f, c);
    decal(f, c);
    sound(f, c);
    reverb(f, c);
    camera(f, c);
    finish_zone(f, c);
    walker(f, c);
    navigation(f, c);
    joint(f, c);
    vehicle(f, c);
    ragdoll(f, c);
    grips(f, c);
    path(f, c);
    rides(f, c);
    water(f, c);
    sequence(f, c);
    let help = "The name of the group that starts here, such as `player`.";
    f.maybe_text(of("spawn", help), &mut c.spawn);
    let help = "The file that says what it does by itself.";
    f.maybe_file(of("mind", help), AssetKind::Mind, &mut c.mind);
    senses(f, c);
    script(f, c);
    let help = "Whether it is not seen when the level starts, with all that hangs on it. A script shows it \
                with `entity.visible = true`, and a cutscene with `visible`. The editor shows it all the same.";
    f.flag(of("hidden", help), &mut c.hidden);
    let mut tags = c.tags.iter().cloned().collect();
    f.texts(
        of("tags", "Words that scripts find it by. All of them."),
        &mut tags,
    );
    c.tags = tags.into_iter().collect();
    f.map(
        of(
            "properties",
            "Values of its own that scripts and tools can read.",
        ),
        "Property",
        of("name", ""),
        &mut c.properties,
        || Value::Number(0.0),
        |f, value| f.any(value),
    );
}

/// What a model or a plant wears.
pub fn worn(f: &mut Fields<'_>, materials: &mut BTreeMap<String, String>) {
    f.map(
        of("materials", "What it wears instead of its own materials."),
        "ModelMaterial",
        of(
            "on",
            "The material in the file, or an empty text for all that are not named.",
        ),
        materials,
        String::new,
        |f, file| f.file(of("file", ""), AssetKind::Material, file),
    );
}

fn model(f: &mut Fields<'_>, c: &mut Components) {
    let help = "What it looks like.";
    let usual = || Model::new("");
    f.part(
        of("model", help),
        "Model",
        &mut c.model,
        usual,
        |f, model| {
            f.file(of("file", "").must(), AssetKind::Model, &mut model.asset);
            let (mut clip, mut graph) = match &model.animation {
                Some(Animation::Clip(clip)) => (Some(clip.clone()), None),
                Some(Animation::Graph(graph)) => (None, Some(graph.clone())),
                None => (None, None),
            };
            let old = clip.clone();
            f.maybe_text(
                of("clip", "The clip of the model that it plays over and over."),
                &mut clip,
            );
            let help = "An animation graph that moves it. It takes the place of a clip.";
            f.maybe_file(of("graph", help), AssetKind::Animation, &mut graph);
            // The one that was just given takes the place of the other.
            model.animation = match (clip, graph) {
                (Some(clip), Some(_)) if old.as_ref() != Some(&clip) => Some(Animation::Clip(clip)),
                (_, Some(graph)) => Some(Animation::Graph(graph)),
                (clip, None) => clip.map(Animation::Clip),
            };
            worn(f, &mut model.materials);
        },
    );
}

/// Turn a collider into another kind of shape that takes up the same room. `bounds` are the middle
/// and the sides of a model.
pub fn reshape(
    collider: &mut Collider,
    kind: &str,
    model: Option<String>,
    bounds: impl Fn(&str) -> Option<[[f32; 3]; 2]>,
) {
    let sides = match &collider.shape {
        Shape::Box(sides) => *sides,
        Shape::Sphere { radius } => [radius * 2.0; 3],
        Shape::Capsule { radius, height } => [radius * 2.0, *height, radius * 2.0],
        Shape::Mesh(asset) => match bounds(asset) {
            Some([middle, sides]) => {
                collider.offset = middle;
                sides.map(|side| side.max(0.01))
            }
            None => [1.0; 3],
        },
    };
    let wide = sides[0].max(sides[2]) * 0.5;
    collider.shape = match (kind, model) {
        ("sphere", _) => Shape::Sphere {
            radius: wide.max(sides[1] * 0.5),
        },
        ("capsule", _) => Shape::Capsule {
            radius: wide,
            height: sides[1].max(wide * 2.0),
        },
        ("mesh", Some(model)) => {
            collider.offset = [0.0; 3];
            Shape::Mesh(model)
        }
        _ => Shape::Box(sides),
    };
}

/// The mass of something that begins to fall.
pub const MASS: f32 = 10.0;

pub fn shape_word(shape: &Shape) -> &'static str {
    match shape {
        Shape::Box(_) => "box",
        Shape::Sphere { .. } => "sphere",
        Shape::Capsule { .. } => "capsule",
        Shape::Mesh(_) => "mesh",
    }
}

fn body_word(body: Body) -> &'static str {
    match body {
        Body::Static => "static",
        Body::Dynamic { .. } => "dynamic",
        Body::Kinematic => "kinematic",
        Body::Character { .. } => "character",
        Body::Sensor => "sensor",
    }
}

/// A shape for physics as one gets it: the triangles of the model, or a box.
pub fn new_collider(parts: &Components) -> Collider {
    let shape = match &parts.model {
        Some(model) => Shape::Mesh(model.asset.clone()),
        None => Shape::Box([1.0; 3]),
    };
    Collider::new(shape, Body::Static)
}

fn collider(f: &mut Fields<'_>, c: &mut Components) {
    let own = c.model.as_ref().map(|model| model.asset.clone());
    let usual = new_collider(c);
    let help = "Its shape for physics. A new one has the triangles of the model, or is a box.";
    let mut now = c.collider.take();
    f.part(of("collider", help), "Collider", &mut now, || usual.clone(), |f, collider| {
        let (old_shape, old_body) = (shape_word(&collider.shape), body_word(collider.body));
        let (mut shape, mut body) = (old_shape, old_body);
        let help = "What is given nothing else has the size of what it was before, or of the model.";
        let words = ["box", "sphere", "capsule", "mesh"];
        f.choice(of("shape", help), "ColliderShape", &words, &mut shape);
        let help = "`static` never moves, `dynamic` is moved by physics, `kinematic` by scripts, a \
                    `character` walks, and a `sensor` only notices.";
        let words = ["static", "dynamic", "kinematic", "character", "sensor"];
        f.choice(of("body", help), "ColliderBody", &words, &mut body);
        if f.writes() {
            // What moves cannot be made of triangles, and who walks is an upright capsule.
            match (body, shape) {
                ("dynamic", "mesh") if old_body != body || old_shape != shape => shape = "box",
                ("character", _) if old_body != body => shape = "capsule",
                _ => {}
            }
            if shape != old_shape {
                let bounds = |asset: &str| f.bounds(asset);
                reshape(collider, shape, own.clone(), bounds);
            }
        }
        let [mut sides, mut round] = [[1.0; 3], [0.5, 1.8, 0.0]];
        let mut mesh = own.clone().unwrap_or_default();
        match &collider.shape {
            Shape::Box(now) => sides = *now,
            Shape::Sphere { radius } => round[0] = *radius,
            Shape::Capsule { radius, height } => round = [*radius, *height, 0.0],
            Shape::Mesh(now) => mesh.clone_from(now),
        }
        let box_ = shape == "box";
        let side = of("size", "Full sides of a box.").unit("m").least(SMALL);
        f.only(box_).numbers(side, &mut sides);
        let radius = of("radius", "Of a sphere or a capsule.").unit("m").least(SMALL);
        f.only(matches!(shape, "sphere" | "capsule")).number(radius, &mut round[0]);
        let height = of("height", "Of a capsule, with both round ends.").unit("m").least(SMALL);
        f.only(shape == "capsule").number(height, &mut round[1]);
        let file = of("model", "The model with the triangles, usually its own.");
        f.only(shape == "mesh").file(file, AssetKind::Model, &mut mesh);
        collider.shape = match shape {
            "sphere" => Shape::Sphere { radius: round[0] },
            "capsule" => Shape::Capsule {
                radius: round[0],
                height: round[1],
            },
            "mesh" => Shape::Mesh(mesh),
            _ => Shape::Box(sides),
        };
        let mut mass = match collider.body {
            Body::Dynamic { mass } | Body::Character { mass } => mass,
            _ => MASS,
        };
        let help = of("mass", "Of what falls or walks.").unit("kg").range(SMALL, 1e9);
        f.only(matches!(body, "dynamic" | "character")).number(help, &mut mass);
        collider.body = match body {
            "dynamic" => Body::Dynamic { mass },
            "kinematic" => Body::Kinematic,
            "character" => Body::Character { mass },
            "sensor" => Body::Sensor,
            _ => Body::Static,
        };
        let help = "The middle of the shape, in the space of the object.";
        f.numbers(of("offset", help).unit("m"), &mut collider.offset);
        let help = "How hard it is to slide on it.";
        f.number(of("friction", help).least(0.0), &mut collider.friction);
        let help = "0 stops dead, 1 bounces back at full speed.";
        f.number(of("bounce", help).least(0.0), &mut collider.bounce);
    });
    c.collider = now;
    if f.writes() {
        fit_breaking(c);
    }
}

const AXES: &str = "Along x, y and z of the world.";

fn falling(f: &mut Fields<'_>, c: &mut Components) {
    let help = "How something dynamic moves, where it differs from other things.";
    f.part(
        of("falling", help),
        "Falling",
        &mut c.falling,
        Falling::default,
        |f, it| {
            let help = "How fast air slows it down, in parts of its speed a second.";
            f.number(of("drag", help).least(0.0), &mut it.drag);
            let help = "The same for how it turns.";
            f.number(of("spin_drag", help).least(0.0), &mut it.spin_drag);
            let help = "Times the gravity of the level. 0 floats, and below that it rises.";
            f.number(of("gravity", help), &mut it.gravity);
            f.flags(of("hold", AXES), &mut it.hold);
            f.flags(
                of("hold_turn", "Around x, y and z of the world."),
                &mut it.hold_turn,
            );
            let help = "Where its weight is, next to its middle.";
            f.maybe_numbers(of("center", help).unit("m"), &mut it.center);
        },
    );
}

/// What holds something that breaks, after what moves it has changed.
pub fn fit_breaking(parts: &mut Components) {
    let stands = (parts.collider.as_ref()).is_some_and(|collider| collider.body == Body::Static);
    if let Some(breakable) = &mut parts.breakable {
        match (stands, breakable.held) {
            (true, Held::Loose) => breakable.held = Held::Bottom,
            (false, Held::Bottom | Held::Top | Held::Edges) => breakable.held = Held::Loose,
            _ => {}
        }
    }
}

/// Something that breaks, as one gets it: weak concrete.
pub fn concrete() -> Breakable {
    Breakable {
        again: 4,
        inside_color: [0.42, 0.41, 0.39],
        ..Breakable::new(BreakPattern::Chunks(40))
    }
}

const PLANK: [f32; 2] = [0.15, 0.8];
const BRICK: [f32; 3] = [0.25, 0.08, 0.12];

fn breakable(f: &mut Fields<'_>, c: &mut Components) {
    let stands = (c.collider.as_ref()).is_some_and(|collider| collider.body == Body::Static);
    let usual = || Breakable {
        held: if stands { Held::Bottom } else { Held::Loose },
        ..Breakable::new(BreakPattern::Chunks(40))
    };
    let help = "It breaks where it is hit hard. It needs a model and a static or dynamic collider.";
    f.part(
        of("breakable", help),
        "Breakable",
        &mut c.breakable,
        usual,
        |f, it| {
            let (mut pattern, mut count, mut plank, mut brick) = ("chunks", 40, PLANK, BRICK);
            match it.pattern {
                BreakPattern::Chunks(now) => count = now,
                BreakPattern::Shards(now) => (pattern, count) = ("shards", now),
                BreakPattern::Planks { width, length } => {
                    (pattern, plank) = ("planks", [width, length]);
                }
                BreakPattern::Bricks(now) => (pattern, brick) = ("bricks", now),
            }
            let help = "Lumps as of stone, shards as of glass, boards, or courses of bricks.";
            let words = ["chunks", "shards", "planks", "bricks"];
            f.choice(of("pattern", help), "BreakPattern", &words, &mut pattern);
            let help = "Of chunks or shards.";
            let pieces = of("pieces", help).range(2.0, MAX_BREAK_PIECES.into());
            f.only(matches!(pattern, "chunks" | "shards"))
                .whole(pieces, &mut count);
            let sides = of("plank", "Width and length of one board.")
                .unit("m")
                .least(SMALL);
            f.only(pattern == "planks").numbers(sides, &mut plank);
            let sides = of("brick", "Length, height and depth of one brick.")
                .unit("m")
                .least(SMALL);
            f.only(pattern == "bricks").numbers(sides, &mut brick);
            it.pattern = match pattern {
                "shards" => BreakPattern::Shards(count),
                "planks" => BreakPattern::Planks {
                    width: plank[0],
                    length: plank[1],
                },
                "bricks" => BreakPattern::Bricks(brick),
                _ => BreakPattern::Chunks(count),
            };
            let help = "How many smaller ones each piece can break into. 1 leaves them whole.";
            f.whole(
                of("again", help).range(1.0, MAX_BREAK_AGAIN.into()),
                &mut it.again,
            );
            let help = "What parts two pieces.";
            f.number(
                of("strength", help).unit("N s/m²").least(SMALL),
                &mut it.strength,
            );
            let help = "What has a dynamic collider weighs what that says.";
            f.number(
                of("density", help).unit("kg/m³").least(SMALL),
                &mut it.density,
            );
            let help = "What a joint bears under its own weight. Without it everything stands that \
                    still hangs together.";
            f.maybe_number(of("bears", help).unit("Pa").least(SMALL), &mut it.bears);
            let mut held = it.held.as_str();
            let help = "What keeps a static one in place. A dynamic one is `loose`.";
            f.choice(
                of("held", help),
                "BreakHeld",
                &Held::ALL.map(Held::as_str),
                &mut held,
            );
            it.held = (Held::ALL.into_iter())
                .find(|known| known.as_str() == held)
                .unwrap_or_default();
            let help = "Another number breaks it another way.";
            f.whole(of("seed", help).range(0.0, u32::MAX.into()), &mut it.seed);
            let help = "On the faces that breaking lays open.";
            f.maybe_file(of("inside", help), AssetKind::Texture, &mut it.inside);
            let color = of("inside_color", "The colour of those faces.")
                .unit(COLOR)
                .least(0.0);
            f.numbers(color, &mut it.inside_color);
            f.maybe_file(
                of("dust", "Particles where it breaks."),
                AssetKind::Effect,
                &mut it.dust,
            );
            f.maybe_file(of("sound", ""), AssetKind::Sound, &mut it.sound);
        },
    );
}

const COLOR: &str = "linear red, green, blue";
const TINT: &str = "linear red, green, blue, and opacity";

/// A lamp as one gets it.
pub fn lamp() -> Light {
    Light {
        kind: LightKind::Point { range: 10.0 },
        color: [1.0; 3],
        intensity: 5.0,
        size: Light::SIZE,
        shadows: false,
    }
}

/// Half angles of a new spot light.
const SPOT: [f32; 2] = [20.0, 30.0];

pub fn spot(range: f32) -> LightKind {
    LightKind::Spot {
        range,
        inner: SPOT[0],
        outer: SPOT[1],
    }
}

fn light(f: &mut Fields<'_>, c: &mut Components) {
    let help = "It shines along its -Z axis.";
    f.part(
        of("light", help),
        "Light",
        &mut c.light,
        lamp,
        |f, light| {
            let (mut kind, mut reach, mut angles) = ("point", 10.0, SPOT);
            match light.kind {
                LightKind::Directional => kind = "directional",
                LightKind::Point { range } => reach = range,
                LightKind::Spot {
                    range,
                    inner,
                    outer,
                } => (kind, reach, angles) = ("spot", range, [inner, outer]),
            }
            let words = ["point", "spot", "directional"];
            f.choice(of("kind", ""), "LightKind", &words, &mut kind);
            f.numbers(of("color", "").unit(COLOR).least(0.0), &mut light.color);
            f.number(of("intensity", "").least(0.0), &mut light.intensity);
            let range = of("range", "How far a point or spot light shines.")
                .unit("m")
                .least(SMALL);
            f.only(kind != "directional").number(range, &mut reach);
            let help = "From the middle to where a spot light begins to fade.";
            let angle = |name, help| of(name, help).unit("degrees").range(0.0, 89.99);
            f.only(kind == "spot")
                .number(angle("inner", help), &mut angles[0]);
            let help = "From the middle to where a spot light ends.";
            f.only(kind == "spot")
                .number(angle("outer", help), &mut angles[1]);
            light.kind = match kind {
                "directional" => LightKind::Directional,
                "spot" => LightKind::Spot {
                    range: reach,
                    inner: angles[0],
                    outer: angles[1],
                },
                _ => LightKind::Point { range: reach },
            };
            let help = "How wide what glows is. Small lamps throw sharp shadows.";
            f.number(of("size", help).unit("m").least(SMALL), &mut light.size);
            f.flag(of("shadows", ""), &mut light.shadows);
        },
    );
}

fn effect(f: &mut Fields<'_>, c: &mut Components) {
    let usual = || Effect::new("");
    let help = "Particles that come from here.";
    f.part(
        of("effect", help),
        "Particles",
        &mut c.effect,
        usual,
        |f, it| {
            f.file(of("file", "").must(), AssetKind::Effect, &mut it.asset);
            f.number(
                of("amount", "1 is as in the file.").least(0.0),
                &mut it.amount,
            );
            f.number(of("size", "1 is as in the file.").least(0.0), &mut it.size);
            f.number(
                of("speed", "1 is as in the file.").least(0.0),
                &mut it.speed,
            );
            f.numbers(of("tint", "").unit(TINT).least(0.0), &mut it.tint);
        },
    );
}

fn decal(f: &mut Fields<'_>, c: &mut Components) {
    let usual = || Decal::new("");
    let help = "A mark on what is below it. Turned, it lies on a wall.";
    f.part(of("decal", help), "Decal", &mut c.decal, usual, |f, it| {
        f.file(of("file", "").must(), AssetKind::Decal, &mut it.asset);
        f.number(
            of("size", "1 is as in the file.").least(SMALL),
            &mut it.size,
        );
        let help = "Which picture of a file with several, from 0.";
        f.whole(
            of("picture", help).range(0.0, u32::MAX.into()),
            &mut it.picture,
        );
        f.numbers(of("tint", "").unit(TINT).least(0.0), &mut it.tint);
    });
}

/// A sound as one gets it.
pub fn new_sound(asset: String, event: Option<String>) -> Sound {
    Sound {
        asset,
        event,
        volume: 1.0,
        pitch: 1.0,
        range: 20.0,
        looping: true,
        autoplay: true,
    }
}

fn sound(f: &mut Fields<'_>, c: &mut Components) {
    let usual = || new_sound(String::new(), None);
    f.part(of("sound", ""), "Sound", &mut c.sound, usual, |f, it| {
        let help = "A sound, or a sound bank if there is an event as well.";
        f.file(of("file", help).must(), AssetKind::Sound, &mut it.asset);
        f.maybe_text(
            of("event", "The event of the bank that it plays."),
            &mut it.event,
        );
        f.number(of("volume", "").least(0.0), &mut it.volume);
        f.number(
            of("pitch", "2 is an octave higher.").least(SMALL),
            &mut it.pitch,
        );
        let help = "Where it falls silent. 0 is heard everywhere.";
        f.number(of("range", help).unit("m").least(0.0), &mut it.range);
        f.flag(of("looping", ""), &mut it.looping);
        f.flag(of("autoplay", "It plays from the start."), &mut it.autoplay);
    });
}

fn reverb(f: &mut Fields<'_>, c: &mut Components) {
    let help = "How a room sounds to who is in it.";
    f.part(
        of("reverb", help),
        "Reverb",
        &mut c.reverb,
        ReverbZone::default,
        |f, it| {
            zone(f, &mut it.shape, &mut it.priority);
            f.number(
                of("fade", "How far it reaches out.").unit("m").least(0.0),
                &mut it.fade,
            );
            let help = "How long it takes to fall silent.";
            f.number(of("decay", help).unit("s").least(SMALL), &mut it.decay);
            let share = |name, help| of(name, help).range(0.0, 1.0);
            f.number(
                share("damping", "How much of the high tones is lost."),
                &mut it.damping,
            );
            f.number(share("wet", "How much of the room is heard."), &mut it.wet);
            f.number(
                share("send", "How much of a sound goes into it."),
                &mut it.send,
            );
        },
    );
}

/// The shape of a zone, and which of two counts.
fn zone(f: &mut Fields<'_>, zone: &mut ZoneShape, priority: &mut i32) {
    let (mut shape, mut size, mut radius) = ("box", [10.0, 4.0, 10.0], 8.0);
    match *zone {
        ZoneShape::Box(now) => size = now,
        ZoneShape::Sphere { radius: now } => (shape, radius) = ("sphere", now),
    }
    f.choice(of("shape", ""), "ZoneShape", &["box", "sphere"], &mut shape);
    let sides = of("size", "Full sides of a box.").unit("m").least(SMALL);
    f.only(shape == "box").numbers(sides, &mut size);
    let far = of("radius", "Of a sphere.").unit("m").least(SMALL);
    f.only(shape == "sphere").number(far, &mut radius);
    *zone = match shape {
        "sphere" => ZoneShape::Sphere { radius },
        _ => ZoneShape::Box(size),
    };
    let help = "The higher one counts where two overlap.";
    f.whole(
        of("priority", help).range(i32::MIN.into(), i32::MAX.into()),
        priority,
    );
}

fn finish_zone(f: &mut Fields<'_>, c: &mut Components) {
    let help = "Pictures taken from within are finished in a way of their own.";
    f.part(
        of("finish", help),
        "FinishZone",
        &mut c.finish,
        FinishZone::default,
        |f, it| {
            zone(f, &mut it.shape, &mut it.priority);
            f.number(
                of("fade", "How far it reaches out.").unit("m").least(0.0),
                &mut it.fade,
            );
            let help = "In place of the one of the level.";
            f.group(of("finish", help), "Finish", &mut it.finish, finish);
        },
    );
}

/// What is done to a picture at the end, in the level or in a zone.
pub fn finish(f: &mut Fields<'_>, it: &mut Finish) {
    let help = |name| match name {
        "exposure" => "What all light is multiplied by.",
        "saturation" => "0 is grey.",
        "contrast" => "How far dark and bright are apart.",
        "bloom" => "How far bright light spills over what is beside it.",
        "vignette" => "How much darker corners are.",
        "warmth" => "From cold to warm.",
        "tint" => "From green to pink.",
        "table" => "How far colours go to those of the color table of the level.",
        "grain" => "As on film.",
        "fringe" => "How far colours come apart towards the corners.",
        "shutter" => {
            "For how much of the time between two pictures it is open. That blurs what moves."
        }
        "dark" => "What the light of dark parts is multiplied by.",
        "middle" => "What the light of parts between is multiplied by.",
        "bright" => "What the light of bright parts is multiplied by.",
        _ => "",
    };
    for (name, slot, [least, most]) in it.numbers() {
        f.number(of(name, help(name)).range(least.into(), most.into()), slot);
    }
    for (name, slot) in it.colors() {
        let color = of(name, help(name)).unit("linear red, green, blue");
        f.numbers(color.range(0.0, Finish::MOST_COLOR.into()), slot);
    }
}

/// A camera as one gets it.
pub const CAMERA: Camera = Camera::USUAL;

fn camera(f: &mut Fields<'_>, c: &mut Components) {
    let help = "It looks along its -Z axis.";
    f.part(
        of("camera", help),
        "Camera",
        &mut c.camera,
        || CAMERA,
        |f, it| {
            let help = "From the top to the bottom of the picture.";
            f.number(
                of("fov", help).unit("degrees").range(SMALL, 179.99),
                &mut it.fov,
            );
            f.number(of("near", "").unit("m").least(SMALL), &mut it.near);
            f.number(of("far", "").unit("m").least(SMALL), &mut it.far);
            let help = "How far away things are sharp. Without it all are.";
            f.maybe_number(of("focus", help).unit("m").least(SMALL), &mut it.focus);
            let [least, most] = [Camera::STOPS.start(), Camera::STOPS.end()];
            let help = "Of the lens. The smaller it is, the more is blurred out of focus.";
            f.number(
                of("stop", help).range((*least).into(), (*most).into()),
                &mut it.stop,
            );
            let most = f64::from(*Camera::BLADES.end());
            let help = "Edges of spots out of focus. They are round with less than three.";
            f.whole(of("blades", help).range(0.0, most), &mut it.blades);
            f.flag(of("active", "The level starts with it."), &mut it.active);
        },
    );
}

fn walker(f: &mut Fields<'_>, c: &mut Components) {
    let help = "It finds its own way. It needs a character or kinematic collider.";
    let usual = || Walker::new(3.5);
    f.part(
        of("walker", help),
        "Walker",
        &mut c.walker,
        usual,
        |f, it| {
            f.number(
                of("speed", "").unit("m/s").range(SMALL, 1000.0),
                &mut it.speed,
            );
            let speed = of("acceleration", "").unit("m/s²").range(SMALL, 1000.0);
            f.number(speed, &mut it.acceleration);
            let help = "Others give way to a higher number.";
            f.whole(of("priority", help).range(0.0, 255.0), &mut it.priority);
            let help = "Which of the sizes of the world it is. Without one it is the first.";
            f.maybe_text(of("size", help), &mut it.size);
        },
    );
}

const AREA: &str = "What the ground counts as there: a name from `nav_areas` of the world.";

fn navigation(f: &mut Fields<'_>, c: &mut Components) {
    let help = "A way that walking alone does not take, such as a jump or a door.";
    f.part(
        of("nav_link", help),
        "NavLink",
        &mut c.nav_link,
        new_link,
        |f, it: &mut NavLink| {
            let help = "Where it leads, in the space of the object.";
            f.numbers(of("to", help).unit("m"), &mut it.end);
            f.flag(of("one_way", ""), &mut it.one_way);
            f.maybe_text(of("area", AREA), &mut it.area);
            let help = "Added to its length.";
            f.number(of("cost", help).unit("m").range(0.0, 1e6), &mut it.cost);
        },
    );
    let help = "A box that changes what the ground in it counts as.";
    let usual = new_volume;
    f.part(
        of("nav_volume", help),
        "NavVolume",
        &mut c.nav_volume,
        usual,
        |f, it: &mut NavVolume| {
            f.numbers(
                of("size", "Full sides.").unit("m").least(SMALL),
                &mut it.size,
            );
            let help = "A name from `nav_areas` of the world. Without one nobody can walk there.";
            f.maybe_text(of("area", help), &mut it.area);
        },
    );
}

const SWINGS: &str = "How often it swings in a second.";
const DAMPS: &str = "0 swings for ever, 1 not at all.";

fn joint(f: &mut Fields<'_>, c: &mut Components) {
    let help = "It holds two things together.";
    let usual = || Joint::new(JointKind::Ball(None));
    f.part(
        of("joint", help),
        "Joint",
        &mut c.joint,
        usual,
        joint_fields,
    );
}

#[derive(Clone)]
struct Motor {
    speed: f32,
    force: f32,
}

#[derive(Clone)]
struct Pull {
    target: f32,
    hertz: f32,
    damping: f32,
    force: Option<f32>,
}

fn joint_fields(f: &mut Fields<'_>, joint: &mut Joint) {
    let mut kind = "fixed";
    let mut limits = None;
    let mut guide = Guide::new([0.0, 1.0, 0.0]);
    let mut swing = 45.0;
    let mut twist = [-45.0, 45.0];
    let (mut end, mut length, mut hertz, mut damping) = ([0.0; 3], None, 2.0, 0.3);
    match joint.kind {
        JointKind::Fixed => {}
        JointKind::Ball(now) => {
            kind = "ball";
            limits = now;
        }
        JointKind::Hinge(now) => (kind, guide) = ("hinge", now),
        JointKind::Slider(now) => (kind, guide) = ("slider", now),
        JointKind::Rope {
            end: now,
            length: long,
        } => (kind, end, length) = ("rope", now, long),
        JointKind::Spring {
            end: now,
            length: long,
            hertz: often,
            damping: calm,
        } => (kind, end, length, hertz, damping) = ("spring", now, long, often, calm),
    }
    if let Some(ball) = limits {
        (guide.axis, swing, twist) = (ball.axis, ball.swing, ball.twist);
    }
    let words = ["fixed", "ball", "hinge", "slider", "rope", "spring"];
    f.choice(of("kind", ""), "JointKind", &words, &mut kind);
    f.maybe_object(
        of("of", "What it holds, if that is not this object."),
        &mut joint.of,
    );
    f.maybe_object(
        of("to", "What it is fastened to. Without it, the world."),
        &mut joint.to,
    );
    let help = "Where it is, in the space of the object.";
    f.numbers(of("at", help).unit("m"), &mut joint.at);
    let (ball, guided) = (kind == "ball", matches!(kind, "hinge" | "slider"));
    let mut limited = limits.is_some();
    let help = "Whether a ball only turns as far as `swing` and `twist`.";
    f.only(ball).flag(of("limited", help), &mut limited);
    let help = "What a hinge turns about, a slider moves along, or a ball leans away from.";
    f.only(guided || ball && limited)
        .numbers(of("axis", help), &mut guide.axis);
    let help = "How far the axis of a ball leans.";
    let angle = of("swing", help).unit("degrees").range(0.0, 180.0);
    f.only(ball && limited).number(angle, &mut swing);
    let help = "How far a ball turns about its axis.";
    let angle = of("twist", help).unit("degrees").range(-180.0, 180.0);
    f.only(ball && limited).numbers(angle, &mut twist);
    let help = "The least and the most of a hinge in degrees, or of a slider in metres.";
    f.only(guided)
        .maybe_numbers(of("limits", help), &mut guide.limits);
    let (mut motor, mut pull) = match guide.drive {
        Some(Drive::Motor { speed, force }) => (Some(Motor { speed, force }), None),
        Some(Drive::Spring {
            target,
            hertz,
            damping,
            force,
        }) => {
            let pull = Pull {
                target,
                hertz,
                damping,
                force,
            };
            (None, Some(pull))
        }
        None => (None, None),
    };
    let had_motor = motor.is_some();
    let usual = || Motor {
        speed: 90.0,
        force: 100.0,
    };
    let help = "It keeps a speed by itself.";
    f.only(guided).part(
        of("motor", help),
        "JointMotor",
        &mut motor,
        usual,
        |f, it| {
            f.number(of("speed", "Degrees or metres a second."), &mut it.speed);
            f.number(
                of("force", "The most that it has.")
                    .unit("N m or N")
                    .least(0.0),
                &mut it.force,
            );
        },
    );
    let usual = || Pull {
        target: 0.0,
        hertz: 2.0,
        damping: 0.7,
        force: None,
    };
    let help = "It goes to an angle or a place and holds it. It takes the place of a motor.";
    f.only(guided).part(
        of("drive", help),
        "JointDrive",
        &mut pull,
        usual,
        |f, it| {
            f.number(of("target", "In degrees or metres."), &mut it.target);
            f.number(of("hertz", SWINGS).range(0.01, 30.0), &mut it.hertz);
            f.number(of("damping", DAMPS).range(0.0, 10.0), &mut it.damping);
            let help = "The most that it has.";
            f.maybe_number(of("force", help).unit("N m or N").least(0.0), &mut it.force);
        },
    );
    guide.drive = match (motor, pull) {
        // The one that was just given takes the place of the other.
        (Some(Motor { speed, force }), pull) if pull.is_none() || !had_motor => {
            Some(Drive::Motor { speed, force })
        }
        (_, pull) => pull.map(|pull| Drive::Spring {
            target: pull.target,
            hertz: pull.hertz,
            damping: pull.damping,
            force: pull.force,
        }),
    };
    let tied = matches!(kind, "rope" | "spring");
    let help = "The other end of a rope or a spring, in the space of the object.";
    f.only(tied).numbers(of("end", help).unit("m"), &mut end);
    let help = "How far apart its ends are. Without it, as they are in the level.";
    let far = of("length", help).unit("m").range(0.0, 1e5);
    f.only(tied).maybe_number(far, &mut length);
    f.only(kind == "spring")
        .number(of("hertz", SWINGS).range(0.01, 30.0), &mut hertz);
    f.only(kind == "spring")
        .number(of("damping", DAMPS).range(0.0, 10.0), &mut damping);
    joint.kind = match kind {
        "ball" => JointKind::Ball(limited.then_some(BallLimits {
            axis: guide.axis,
            swing,
            twist,
        })),
        "hinge" => JointKind::Hinge(guide),
        "slider" => JointKind::Slider(guide),
        "rope" => JointKind::Rope { end, length },
        "spring" => JointKind::Spring {
            end,
            length,
            hertz,
            damping,
        },
        _ => JointKind::Fixed,
    };
    let help = "What pulls it apart.";
    f.maybe_number(
        of("break_force", help).unit("N").least(SMALL),
        &mut joint.break_force,
    );
    let help = "What twists it apart.";
    f.maybe_number(
        of("break_torque", help).unit("N m").least(SMALL),
        &mut joint.break_torque,
    );
    f.flag(
        of("touch", "Whether the two still collide with each other."),
        &mut joint.touch,
    );
}

fn vehicle(f: &mut Fields<'_>, c: &mut Components) {
    let help =
        "It drives on the wheels right below it. It needs a dynamic collider and faces its -Z.";
    f.part(
        of("vehicle", help),
        "Vehicle",
        &mut c.vehicle,
        Vehicle::default,
        |f, it| {
            let help = "What pushes it from standing still.";
            f.number(of("force", help).unit("N").least(0.0), &mut it.force);
            let help = "Where nothing of that is left.";
            f.number(of("top", help).unit("m/s").least(SMALL), &mut it.top);
            f.number(of("brake", "").unit("N").least(0.0), &mut it.brake);
            let help = "How far the wheels turn.";
            f.number(
                of("steer", help).unit("degrees").range(0.0, 80.0),
                &mut it.steer,
            );
            f.number(
                of("grip", "Friction of the tyres.").least(0.0),
                &mut it.grip,
            );
            let help = "Of the air at one metre a second.";
            f.number(of("drag", help).unit("N").least(0.0), &mut it.drag);
            let help = "What that air presses it down with.";
            f.number(of("down", help).unit("N").least(0.0), &mut it.down);
            let help = "How much its axles resist to lean, in parts of what the springs do.";
            f.number(of("stabilizer", help).least(0.0), &mut it.stabilizer);
            let help = "How firmly the driven wheels of an axle turn together.";
            f.number(of("lock", help).range(0.0, 1.0), &mut it.lock);
            let help = "How far it leans in bends and dives as it brakes.";
            f.number(of("roll", help).range(0.0, 1.0), &mut it.roll);
            let help = "For going forwards. Without any, the force falls evenly.";
            f.whole(of("gears", help).range(0.0, 12.0), &mut it.gears);
        },
    );
    let help = "A wheel of the vehicle right above it.";
    f.part(
        of("wheel", help),
        "Wheel",
        &mut c.wheel,
        Wheel::default,
        |f, it| {
            f.number(of("radius", "").unit("m").least(SMALL), &mut it.radius);
            let help = "How far it can move up.";
            f.number(of("travel", help).unit("m").least(SMALL), &mut it.travel);
            let help = "How often the vehicle bounces on its springs in a second.";
            f.number(of("hertz", help).range(0.1, 30.0), &mut it.hertz);
            f.number(
                of("damping", "0 bounces for ever, 1 not at all.").range(0.0, 10.0),
                &mut it.damping,
            );
            f.flag(of("steered", ""), &mut it.steered);
            f.flag(of("driven", ""), &mut it.driven);
            f.flag(of("braked", ""), &mut it.braked);
        },
    );
}

fn ragdoll(f: &mut Fields<'_>, c: &mut Components) {
    let help = "A figure that can fall down without strength.";
    f.part(
        of("ragdoll", help),
        "Ragdoll",
        &mut c.ragdoll,
        Default::default,
        |f, it| {
            let help = "Without it, that of the collider or as its size.";
            f.maybe_number(of("mass", help).unit("kg").least(SMALL), &mut it.mass);
            f.flag(of("limp", "It lies there from the start."), &mut it.limp);
        },
    );
}

fn grips(f: &mut Fields<'_>, c: &mut Components) {
    let help = "The joint of the figure above it that it hangs on.";
    f.maybe_text(of("parent_joint", help), &mut c.parent_joint);
    let mut grips = c.grips.take().unwrap_or_default();
    f.map(
        of("grips", "Where the hands of who carries it go."),
        "Grip",
        of("joint", "The joint of who carries it, such as `hand.r`."),
        &mut grips,
        Grip::default,
        |f, grip| {
            f.numbers(
                of("at", "In the space of the object.").unit("m").must(),
                &mut grip.at,
            );
            let help = "How the hand is turned, around x, then y, then z.";
            f.maybe_numbers(of("degrees", help).unit("degrees"), &mut grip.degrees);
        },
    );
    c.grips = (!grips.is_empty()).then_some(grips);
}

/// Ten metres ahead, for an object that gets a path.
pub fn new_path() -> Path {
    let points = [[0.0; 3], [0.0, 0.0, -10.0]].map(PathPoint::new);
    Path {
        points: points.into(),
        ..Path::default()
    }
}

fn path(f: &mut Fields<'_>, c: &mut Components) {
    let help = "A line through the level that starts here, and what lies and stands on it.";
    f.part(
        of("path", help),
        "Path",
        &mut c.path,
        new_path,
        |f, path| {
            f.flag(
                of("closed", "Whether the last point leads back to the first."),
                &mut path.closed,
            );
            let help = "From side to side, where a point says nothing else.";
            f.number(of("width", help).unit("m").least(SMALL), &mut path.width);
            let usual = || PathPoint::new([0.0; 3]);
            let help = "All of its points, in the space of the object. Two or more.";
            f.list(
                of("points", help),
                "PathPoint",
                &mut path.points,
                usual,
                point,
            );
            f.part(
                of("road", ""),
                "Road",
                &mut path.road,
                || Road::new(Lies::Shape(4.0)),
                road,
            );
            let usual = || PathRow::new(InRow::Model(String::new()), 5.0);
            let help = "What stands along it.";
            f.list(of("rows", help), "PathRow", &mut path.rows, usual, row);
        },
    );
}

fn point(f: &mut Fields<'_>, point: &mut PathPoint) {
    f.numbers(of("at", "").unit("m").must(), &mut point.at);
    let (mut bend, mut before, mut after) = ("smooth", [0.0; 3], [0.0; 3]);
    match point.bend {
        Bend::Smooth => {}
        Bend::Corner => bend = "corner",
        Bend::Handles {
            before: from,
            after: to,
        } => (bend, before, after) = ("handles", from, to),
    }
    let help = "How the path goes through it: smoothly, straight, or towards its handles.";
    f.choice(
        of("bend", help),
        "PathBend",
        &["smooth", "corner", "handles"],
        &mut bend,
    );
    let help = "The handle before it, counted from the point.";
    f.only(bend == "handles")
        .numbers(of("before", help).unit("m"), &mut before);
    let help = "The handle after it, counted from the point.";
    f.only(bend == "handles")
        .numbers(of("after", help).unit("m"), &mut after);
    point.bend = match bend {
        "corner" => Bend::Corner,
        "handles" => Bend::Handles { before, after },
        _ => Bend::Smooth,
    };
    f.maybe_number(of("width", "").unit("m").least(SMALL), &mut point.width);
    let help = "How far the path leans to its right side here.";
    f.number(
        of("roll", help).unit("degrees").range(-360.0, 360.0),
        &mut point.roll,
    );
}

fn road(f: &mut Fields<'_>, road: &mut Road) {
    let (mut lies, mut fade) = match road.lies {
        Lies::Follow => ("follow", 4.0),
        Lies::Shape(fade) => ("shape", fade),
        Lies::Free => ("free", 4.0),
    };
    let help = "It follows the ground, shapes it, or is free of it like a bridge.";
    f.choice(
        of("lies", help),
        "RoadLies",
        &["follow", "shape", "free"],
        &mut lies,
    );
    let help = "How far beside it the ground goes back to its own height, where it shapes it.";
    f.only(lies == "shape")
        .number(of("fade", help).unit("m").least(0.0), &mut fade);
    road.lies = match lies {
        "follow" => Lies::Follow,
        "free" => Lies::Free,
        _ => Lies::Shape(fade),
    };
    let help = "How far beyond its sides the ground is like below it.";
    f.number(of("wider", help).unit("m").least(0.0), &mut road.wider);
    f.maybe_text(
        of("paint", "The layer of the ground below it."),
        &mut road.paint,
    );
    let help = "What it is made of. Without it the ground is all there is.";
    let usual = RoadSurface::default;
    f.part(
        of("surface", help),
        "RoadSurface",
        &mut road.surface,
        usual,
        |f, it| {
            f.maybe_file(of("texture", ""), AssetKind::Texture, &mut it.texture);
            f.maybe_file(of("normal", ""), AssetKind::Texture, &mut it.normal);
            let help = "It takes the place of the pictures, the colour and the roughness.";
            f.maybe_file(of("material", help), AssetKind::Material, &mut it.material);
            let help = "What the picture covers across and along. 0 across is the whole width.";
            f.numbers(of("tile", help).unit("m").least(0.0), &mut it.tile);
            f.numbers(of("color", "").unit(COLOR).least(0.0), &mut it.color);
            f.number(of("roughness", "").range(0.0, 1.0), &mut it.roughness);
            let help = "How far down its sides go.";
            f.number(of("thick", help).unit("m").least(0.0), &mut it.thick);
            f.number(of("friction", "").least(0.0), &mut it.friction);
        },
    );
}

fn row(f: &mut Fields<'_>, row: &mut PathRow) {
    let (mut model, mut prefab) = match &row.what {
        InRow::Model(name) if name.is_empty() => (None, None),
        InRow::Model(name) => (Some(name.clone()), None),
        InRow::Prefab(name) => (None, Some(name.clone())),
    };
    f.maybe_file(
        of("model", "This or a prefab."),
        AssetKind::Model,
        &mut model,
    );
    f.maybe_text(of("prefab", "Its name in the level."), &mut prefab);
    match (model, prefab) {
        (Some(model), None) => row.what = InRow::Model(model),
        (None, Some(prefab)) => row.what = InRow::Prefab(prefab),
        _ if f.writes() => f.fail("what stands along a path is either a `model` or a `prefab`"),
        _ => {}
    }
    let help = "What a model wears instead of its own.";
    f.maybe_file(of("material", help), AssetKind::Material, &mut row.material);
    f.number(
        of("every", "From one to the next.")
            .unit("m")
            .least(0.05)
            .must(),
        &mut row.every,
    );
    let help = "What stays empty at the beginning and at the end.";
    f.numbers(of("gaps", help).unit("m").least(0.0), &mut row.gaps);
    f.number(
        of("side", "To the right of the path.").unit("m"),
        &mut row.side,
    );
    f.number(of("up", "Above the path.").unit("m"), &mut row.up);
    f.number(
        of("turn", "Around the axis up.").unit("degrees"),
        &mut row.turn,
    );
    f.number(of("size", "").least(SMALL), &mut row.size);
    let help = "The distance changes a little so that the last one ends with the path.";
    f.flag(of("fit", help), &mut row.fit);
    f.flag(
        of("ground", "They stand on the ground instead of the path."),
        &mut row.ground,
    );
    f.flag(
        of("upright", "They stay upright on slopes."),
        &mut row.upright,
    );
    f.flag(of("bend", "The model bends like the path."), &mut row.bend);
    let mut solid = match row.solid {
        Solid::Exact => "exact",
        Solid::Box => "box",
        Solid::Not => "not",
    };
    let help = "How a model is in the way. `box` is for those that bend.";
    f.choice(
        of("solid", help),
        "RowSolid",
        &["exact", "box", "not"],
        &mut solid,
    );
    row.solid = match solid {
        "box" => Solid::Box,
        "not" => Solid::Not,
        _ => Solid::Exact,
    };
}

fn rides(f: &mut Fields<'_>, c: &mut Components) {
    let help = "It moves along the path of another object.";
    let usual = || Rides::new(0, 3.0);
    f.part(of("rides", help), "Ride", &mut c.rides, usual, |f, it| {
        f.object(of("path", "The object with the path.").must(), &mut it.path);
        f.number(
            of("speed", "Below zero it goes backwards.").unit("m/s"),
            &mut it.speed,
        );
        let help = "How far from the beginning of the path it starts.";
        f.number(of("start", help).unit("m"), &mut it.start);
        let mut end = match it.end {
            AtEnd::Stop => "stop",
            AtEnd::Again => "again",
            AtEnd::Back => "back",
        };
        let help = "At the end of the path it stops, begins again, or turns back.";
        f.choice(
            of("ends", help),
            "RideEnd",
            &["stop", "again", "back"],
            &mut end,
        );
        it.end = match end {
            "again" => AtEnd::Again,
            "back" => AtEnd::Back,
            _ => AtEnd::Stop,
        };
        let help = "It stays next to the nearest thing with this tag instead.";
        f.maybe_text(of("near", help), &mut it.near);
        let mut turns = match it.turns {
            RideTurn::No => "no",
            RideTurn::Along => "along",
            RideTurn::Near => "near",
        };
        let help = "Its -Z axis points nowhere else, along the path, or to what it stays near.";
        f.choice(
            of("turns", help),
            "RideTurn",
            &["no", "along", "near"],
            &mut turns,
        );
        it.turns = match turns {
            "along" => RideTurn::Along,
            "near" => RideTurn::Near,
            _ => RideTurn::No,
        };
    });
}

/// Metres along the sides of a new lake.
pub const LAKE: f32 = 20.0;
/// Metres beside a new river in which the ground goes back to its own height.
pub const FADE: f32 = 4.0;
/// Metres from the lowest to the highest place of new waves, and from one to the next.
pub const WAVES: Waves = Waves {
    height: 0.3,
    length: 8.0,
    to: 0.0,
};

/// Water for an object: a river if it has a path, else a lake.
pub fn new_water(parts: &Components) -> Water {
    Water::new(match parts.path {
        Some(_) => WaterKind::River { bed: Some(FADE) },
        None => WaterKind::Lake([LAKE; 2]),
    })
}

fn water(f: &mut Fields<'_>, c: &mut Components) {
    let usual = new_water(c);
    let help = "Its surface is as high as the object, or as its path.";
    let usual = || usual.clone();
    f.part(
        of("water", help),
        "Water",
        &mut c.water,
        usual,
        |f, water| {
            let (mut kind, mut size, mut bed) = ("sea", [LAKE; 2], Some(FADE));
            match water.kind {
                WaterKind::Sea => {}
                WaterKind::Lake(now) => (kind, size) = ("lake", now),
                WaterKind::River { bed: now } => (kind, bed) = ("river", now),
            }
            let old = kind;
            let help = "The sea is wherever the ground is lower, and a river needs a path.";
            f.choice(
                of("kind", help),
                "WaterKind",
                &["sea", "lake", "river"],
                &mut kind,
            );
            let sides = of("size", "Of a lake, across and along.")
                .unit("m")
                .least(SMALL);
            f.only(kind == "lake").numbers(sides, &mut size);
            let help = "A river digs its bed, and the ground is back at its height after this.";
            f.only(kind == "river")
                .maybe_number(of("bed", help).unit("m").least(0.0), &mut bed);
            let usual = water.deep == Water::usual_depth(water.kind);
            water.kind = match kind {
                "lake" => WaterKind::Lake(size),
                "river" => WaterKind::River { bed },
                _ => WaterKind::Sea,
            };
            if kind != old && usual {
                water.deep = Water::usual_depth(water.kind);
            }
            let help = "How far down it goes.";
            f.number(of("deep", help).unit("m").least(SMALL), &mut water.deep);
            let help =
                "To the right of the object and backwards. A river has the first, along its path.";
            f.numbers(of("flow", help).unit("m/s"), &mut water.flow);
            f.part(
                of("waves", ""),
                "Waves",
                &mut water.waves,
                || WAVES,
                |f, waves| {
                    let help = "From the lowest to the highest place, at most 0.14 of the length.";
                    f.number(of("height", help).unit("m").least(SMALL), &mut waves.height);
                    let help = "From one crest to the next.";
                    f.number(of("length", help).unit("m").least(SMALL), &mut waves.length);
                    let help = "Where they go, to the left of -Z.";
                    f.number(of("to", help).unit("degrees"), &mut waves.to);
                },
            );
            f.numbers(
                of("color", "Of deep water.").unit(COLOR).least(0.0),
                &mut water.color,
            );
            let help = "How far one sees into it.";
            f.number(of("clear", help).unit("m").least(SMALL), &mut water.clear);
            f.number(
                of("foam", "White water along shores.").range(0.0, 1.0),
                &mut water.foam,
            );
        },
    );
}

fn sequence(f: &mut Fields<'_>, c: &mut Components) {
    let usual = || Sequence::new("");
    let help = "A cutscene that happens around it.";
    f.part(
        of("sequence", help),
        "Cutscene",
        &mut c.sequence,
        usual,
        |f, it| {
            f.file(of("file", "").must(), AssetKind::Sequence, &mut it.asset);
            let help = "It plays from the start. Otherwise a script starts it.";
            f.flag(of("start", help), &mut it.start);
            f.number(of("speed", "2 is twice as fast.").least(0.0), &mut it.speed);
            f.map(
                of("roles", "Who plays what."),
                "Role",
                of("role", ""),
                &mut it.roles,
                || 0,
                |f, id| f.object(of("object", ""), id),
            );
        },
    );
}

fn senses(f: &mut Fields<'_>, c: &mut Components) {
    let help = "Whom it sees and hears.";
    f.part(
        of("senses", help),
        "Senses",
        &mut c.senses,
        Senses::default,
        |f, it| {
            f.number(
                of("sight", "0 is blind.").unit("m").least(0.0),
                &mut it.sight,
            );
            let help = "What it sees, from one side to the other.";
            f.number(
                of("angle", help).unit("degrees").range(0.0, 360.0),
                &mut it.angle,
            );
            let help = "Within this it notices everybody in sight, also behind its back.";
            f.number(of("near", help).unit("m").least(0.0), &mut it.near);
            let help = "How long somebody far away is in sight until it notices.";
            f.number(of("notice", help).unit("s").least(0.0), &mut it.notice);
            let help = "Times how far a noise carries. 0 is deaf.";
            f.number(of("hearing", help).least(0.0), &mut it.hearing);
            let help = "Until it forgets somebody.";
            f.number(of("remember", help).unit("s").least(0.0), &mut it.remember);
            f.texts(of("of", "The tags of those that count."), &mut it.of);
        },
    );
}

fn script(f: &mut Fields<'_>, c: &mut Components) {
    f.part(
        of("script", ""),
        "Script",
        &mut c.script,
        Script::default,
        |f, it| {
            f.file(of("file", "").must(), AssetKind::Script, &mut it.asset);
            f.map(
                of("params", "The values that the script asks for."),
                "Param",
                of("name", ""),
                &mut it.params,
                || Value::Number(0.0),
                |f, value| f.any(value),
            );
        },
    );
}
