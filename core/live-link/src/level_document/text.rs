//! The text form: one fact per line, blocks and names in a fixed order, shortest exact numbers.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::str::FromStr;
use std::sync::Arc;

use foundation::json::{parse_json, write_escaped_str};
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;

use super::grips::{grip, grip_lines};
use super::paths::part;
use super::scene::role;
use super::{
    Air, Animation, Asset, AssetKind, Body, BreakPattern, Breakable, Camera, Clearing, Collider,
    ComponentKind, Components, Content, Curve, Decal, Effect, Entity, Falling, Finish, FinishZone,
    Fog, GroundLayer, Held, Joint, LEVEL_DOCUMENT_HEADER, LayerMix, LevelDocument, Light,
    LightKind, Look, MAX_CLEARINGS, MAX_DOCUMENT_BYTES, MAX_GROUND_LAYERS, MAX_HEIGHTFIELD_SIDE,
    MAX_PLANTS, Mist, Model, Moon, NavLink, NavSize, NavVolume, Override, Parts, Path, Plant,
    Prefab, PrefabInstance, PrefabNode, Ragdoll, ReverbZone, Rides, Script, Senses, Sequence,
    Shape, Sound, Sun, Terrain, Value, Vehicle, Walker, Water, Wheel, WorldSettings, ZoneShape,
};
use crate::level::{LEVEL_HEADER, LevelError, PlayableLevel, SculptStamp, TerrainHeightfield};

// ---------------------------------------------------------------- writing

/// The shortest text that reads back as the same number.
pub(super) fn number(value: impl std::fmt::Debug) -> String {
    let mut out = String::new();
    push_number(value, &mut out);
    out
}

fn push_number(value: impl std::fmt::Debug, out: &mut String) {
    // Writing to a text does not fail.
    let _ = write!(out, "{value:?}");
    if out.ends_with(".0") {
        out.truncate(out.len() - 2);
    }
}

pub(super) fn numbers(values: &[f32]) -> String {
    // Room for numbers as long as they usually are.
    let mut out = String::with_capacity(values.len() * 12);
    for (i, value) in values.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        push_number(value, &mut out);
    }
    out
}

pub(super) fn quoted(text: &str) -> String {
    let mut out = String::new();
    write_escaped_str(text, &mut out);
    out
}

/// Lines of the file. `start` opens a block, `line` adds to it.
struct Writer {
    out: String,
    prefix: String,
}

impl Writer {
    fn start(&mut self, line: &str) {
        self.out.push('\n');
        self.out.push_str(line);
        self.out.push('\n');
        self.prefix.clear();
        self.prefix.push_str("  ");
    }

    fn line(&mut self, line: &str) {
        self.out.push_str(&self.prefix);
        self.out.push_str(line);
        self.out.push('\n');
    }

    fn values(&mut self, word: &str, values: &BTreeMap<String, Value>) {
        for (key, value) in values {
            let text = match value {
                Value::Bool(v) => v.to_string(),
                Value::Number(v) => number(v),
                Value::Text(v) => quoted(v),
                Value::Vec3(v) => numbers(v),
                Value::Entity(v) => v.to_string(),
                Value::Asset(v) => v.clone(),
            };
            self.line(&format!("{word} {key} {} {text}", value.type_name()));
        }
    }

    fn transform(&mut self, t: &Transform) {
        if t.translation != Vec3::ZERO {
            self.line(&format!("position {}", numbers(&t.translation.to_array())));
        }
        if t.rotation != Quat::IDENTITY {
            self.line(&format!("rotation {}", numbers(&t.rotation.to_xyzw())));
        }
        if t.scale != Vec3::ONE {
            self.line(&format!("scale {}", numbers(&t.scale.to_array())));
        }
    }

    fn components(&mut self, c: &Components) {
        if let Some(model) = &c.model {
            let mut line = format!("model {}", model.asset);
            match &model.animation {
                Some(Animation::Clip(clip)) => {
                    let _ = write!(line, " animation {}", quoted(clip));
                }
                Some(Animation::Graph(asset)) => {
                    let _ = write!(line, " graph {asset}");
                }
                None => {}
            }
            for (part, asset) in &model.materials {
                let _ = write!(line, " material {asset}");
                if !part.is_empty() {
                    let _ = write!(line, " on {}", quoted(part));
                }
            }
            self.line(&line);
        }
        if let Some(collider) = &c.collider {
            self.line(&collider_line(collider));
        }
        if let Some(falling) = c.falling {
            self.line(&falling.write());
        }
        if let Some(breakable) = &c.breakable {
            self.breakable(breakable);
        }
        if let Some(light) = &c.light {
            let mut line = match light.kind {
                LightKind::Directional => "light directional".to_owned(),
                LightKind::Point { range } => format!("light point {}", number(range)),
                LightKind::Spot {
                    range,
                    inner,
                    outer,
                } => {
                    format!("light spot {}", numbers(&[range, inner, outer]))
                }
            };
            let _ = write!(
                line,
                " color {} intensity {}",
                numbers(&light.color),
                number(light.intensity)
            );
            if light.size != Light::SIZE {
                let _ = write!(line, " size {}", number(light.size));
            }
            line.push_str(if light.shadows { " shadows" } else { "" });
            self.line(&line);
        }
        if let Some(effect) = &c.effect {
            let mut line = format!("effect {}", effect.asset);
            for (word, value) in [
                ("amount", effect.amount),
                ("size", effect.size),
                ("speed", effect.speed),
            ] {
                if value != 1.0 {
                    let _ = write!(line, " {word} {}", number(value));
                }
            }
            if effect.tint != [1.0; 4] {
                let _ = write!(line, " tint {}", numbers(&effect.tint));
            }
            self.line(&line);
        }
        if let Some(decal) = &c.decal {
            let mut line = format!("decal {}", decal.asset);
            if decal.size != 1.0 {
                let _ = write!(line, " size {}", number(decal.size));
            }
            if decal.picture != 0 {
                let _ = write!(line, " picture {}", decal.picture);
            }
            if decal.tint != [1.0; 4] {
                let _ = write!(line, " tint {}", numbers(&decal.tint));
            }
            self.line(&line);
        }
        if let Some(sound) = &c.sound {
            let mut line = format!("sound {}", sound.asset);
            if let Some(event) = &sound.event {
                let _ = write!(line, " event {}", quoted(event));
            }
            let _ = write!(
                line,
                " volume {} pitch {} range {}",
                number(sound.volume),
                number(sound.pitch),
                number(sound.range)
            );
            line.push_str(if sound.looping { " loop" } else { "" });
            line.push_str(if sound.autoplay { " autoplay" } else { "" });
            self.line(&line);
        }
        if let Some(reverb) = &c.reverb {
            let mut line = format!("reverb {}", zone_words(reverb.shape));
            let _ = write!(
                line,
                " decay {} damping {} wet {} send {} fade {} priority {}",
                number(reverb.decay),
                number(reverb.damping),
                number(reverb.wet),
                number(reverb.send),
                number(reverb.fade),
                reverb.priority
            );
            self.line(&line);
        }
        if let Some(zone) = &c.finish {
            let mut line = format!("finish {}", zone_words(zone.shape));
            let _ = write!(
                line,
                " fade {} priority {}",
                number(zone.fade),
                zone.priority
            );
            finish_words(zone.finish, &mut line);
            self.line(&line);
        }
        if let Some(camera) = &c.camera {
            let mut line = format!(
                "camera fov {} near {} far {}",
                number(camera.fov),
                number(camera.near),
                number(camera.far)
            );
            let usual = Camera::default();
            if let Some(focus) = camera.focus {
                line += &format!(" focus {}", number(focus));
            }
            if camera.stop != usual.stop {
                line += &format!(" stop {}", number(camera.stop));
            }
            if camera.blades != usual.blades {
                line += &format!(" blades {}", camera.blades);
            }
            line.push_str(if camera.active { " active" } else { "" });
            self.line(&line);
        }
        if let Some(walker) = &c.walker {
            let mut line = format!(
                "walker speed {} acceleration {}",
                number(walker.speed),
                number(walker.acceleration)
            );
            if walker.priority != 0 {
                let _ = write!(line, " priority {}", walker.priority);
            }
            if let Some(size) = &walker.size {
                let _ = write!(line, " size {size}");
            }
            self.line(&line);
        }
        if let Some(link) = &c.nav_link {
            let mut line = format!("nav-link end {}", numbers(&link.end));
            line.push_str(if link.one_way { " one-way" } else { "" });
            if let Some(area) = &link.area {
                let _ = write!(line, " area {area}");
            }
            if link.cost != 0.0 {
                let _ = write!(line, " cost {}", number(link.cost));
            }
            self.line(&line);
        }
        if let Some(volume) = &c.nav_volume {
            let mut line = format!("nav-volume box {}", numbers(&volume.size));
            match &volume.area {
                Some(area) => {
                    let _ = write!(line, " area {area}");
                }
                None => line.push_str(" blocked"),
            }
            self.line(&line);
        }
        if let Some(joint) = &c.joint {
            self.line(&format!("joint {}", joint.write()));
        }
        if let Some(vehicle) = c.vehicle {
            self.line(&vehicle.write());
        }
        if let Some(wheel) = c.wheel {
            self.line(&wheel.write());
        }
        if let Some(ragdoll) = c.ragdoll {
            self.line(&ragdoll.write());
        }
        if let Some(joint) = &c.parent_joint {
            self.line(&format!("parent-joint {}", quoted(joint)));
        }
        for grip in c.grips.iter().flat_map(grip_lines) {
            self.line(&grip);
        }
        for line in c.path.iter().flat_map(Path::lines) {
            self.line(&line);
        }
        if let Some(rides) = &c.rides {
            self.line(&rides.write());
        }
        if let Some(water) = &c.water {
            self.line(&water.write());
        }
        if let Some(sequence) = &c.sequence {
            self.line(&sequence.write());
            for role in sequence.role_lines() {
                self.line(&role);
            }
        }
        if let Some(group) = &c.spawn {
            self.line(&format!("spawn {group}"));
        }
        if let Some(mind) = &c.mind {
            self.line(&format!("mind {mind}"));
        }
        if let Some(senses) = &c.senses {
            self.line(&senses.write());
        }
        if let Some(script) = &c.script {
            self.line(&format!("script {}", script.asset));
            self.values("param", &script.params);
        }
        if c.hidden {
            self.line("hidden");
        }
        if !c.tags.is_empty() {
            let tags: Vec<_> = c.tags.iter().map(String::as_str).collect();
            self.line(&format!("tags {}", tags.join(" ")));
        }
        self.values("property", &c.properties);
    }

    fn breakable(&mut self, b: &Breakable) {
        let mut line = "breakable ".to_owned();
        let _ = match b.pattern {
            BreakPattern::Chunks(count) => write!(line, "chunks {count}"),
            BreakPattern::Shards(count) => write!(line, "shards {count}"),
            BreakPattern::Planks { width, length } => {
                write!(line, "planks {} {}", number(width), number(length))
            }
            BreakPattern::Bricks(size) => write!(line, "bricks {}", numbers(&size)),
        };
        if b.again != 1 {
            let _ = write!(line, " again {}", b.again);
        }
        let _ = write!(
            line,
            " strength {} density {}",
            number(b.strength),
            number(b.density)
        );
        if let Some(bears) = b.bears {
            let _ = write!(line, " bears {}", number(bears));
        }
        let _ = write!(line, " held {} seed {}", b.held.as_str(), b.seed);
        if let Some(texture) = &b.inside {
            let _ = write!(line, " inside {texture}");
        }
        let _ = write!(line, " color {}", numbers(&b.inside_color));
        for (word, name) in [("dust", &b.dust), ("sound", &b.sound)] {
            if let Some(name) = name {
                let _ = write!(line, " {word} {name}");
            }
        }
        self.line(&line);
    }

    fn instance(&mut self, instance: &PrefabInstance) {
        self.line(&format!("copy-of {}", instance.prefab));
        for (node, change) in &instance.overrides {
            self.prefix = format!("  override {node} ");
            for kind in &change.remove {
                self.line(&format!("without {}", kind.as_str()));
            }
            if let Some(position) = &change.position {
                self.line(&format!("position {}", numbers(position)));
            }
            if let Some(rotation) = &change.rotation {
                self.line(&format!("rotation {}", numbers(&rotation.to_xyzw())));
            }
            if let Some(scale) = &change.scale {
                self.line(&format!("scale {}", numbers(scale)));
            }
            self.components(&change.set);
            self.values("param", &change.params);
            self.prefix = "  ".to_owned();
        }
    }

    fn air(&mut self, air: &Air) {
        let usual = Air::default();
        let mut line = format!("sky-air {}", number(air.dust));
        for (word, value, usual) in [
            ("density", air.density, usual.density),
            ("clouds", air.clouds, usual.clouds),
            ("clouds-from", air.clouds_from, usual.clouds_from),
            ("clouds-high", air.clouds_high, usual.clouds_high),
            ("ice", air.ice, usual.ice),
            ("above", air.above, usual.above),
            ("stars", air.stars, usual.stars),
        ] {
            if value != usual {
                line += &format!(" {word} {}", number(value));
            }
        }
        if air.land != usual.land {
            line += &format!(" land {}", numbers(&air.land));
        }
        line += &air.moon.words();
        self.line(&line);
    }

    fn look(&mut self, look: &Look) {
        let usual = Look::default();
        let curve = Curve::ALL.iter().find(|(curve, _)| *curve == look.curve);
        let mut line = format!("look {}", curve.map_or("neutral", |(_, name)| name));
        if look.exposure != usual.exposure {
            line += &format!(" exposure {}", number(look.exposure));
        }
        if look.white != usual.white {
            line += &format!(" white {}", number(look.white));
        }
        if look.adapt != usual.adapt {
            line += &format!(" adapt {}", number(look.adapt));
        }
        if look.stops != usual.stops {
            line += &format!(" stops {}", numbers(&look.stops));
        }
        if look.even != usual.even {
            line += &format!(" even {}", numbers(&look.even));
        }
        self.line(&line);
    }

    fn finish(&mut self, world: &WorldSettings) {
        let mut line = "finish".to_owned();
        if let Some(name) = &world.color_table {
            line += &format!(" colors {name}");
        }
        finish_words(world.finish, &mut line);
        self.line(&line);
    }

    fn world(&mut self, world: &WorldSettings) {
        self.start("world");
        self.line(&format!("size {}", numbers(&world.size)));
        self.line(&format!("gravity {}", numbers(&world.gravity)));
        if world.wind != [0.0; 3] {
            self.line(&format!("wind {}", numbers(&world.wind)));
        }
        self.line(&format!("sky-top {}", numbers(&world.sky.top)));
        self.line(&format!("sky-horizon {}", numbers(&world.sky.horizon)));
        self.line(&format!("sky-ambient {}", number(world.sky.ambient)));
        if let Some(texture) = &world.sky.texture {
            self.line(&format!("sky-texture {texture}"));
        }
        if let Some(air) = &world.sky.air {
            self.air(air);
        }
        if world.sky.bounce != 0.0 {
            self.line(&format!("bounce {}", number(world.sky.bounce)));
        }
        if world.sky.mirrors != 0.0 {
            self.line(&format!("mirrors {}", number(world.sky.mirrors)));
        }
        if let Some(sun) = &world.sun {
            self.line(&format!(
                "sun {} color {} intensity {}{}",
                numbers(&sun.direction),
                numbers(&sun.color),
                number(sun.intensity),
                if sun.shadows { " shadows" } else { "" }
            ));
        }
        if let Some(fog) = &world.fog {
            self.line(&format!(
                "fog {} density {} start {}",
                numbers(&fog.color),
                number(fog.density),
                number(fog.start)
            ));
        }
        if let Some(mist) = &world.mist {
            let plain = Mist::default();
            let mut line = format!("mist {}", number(mist.density));
            for (name, value, usual) in [
                ("height", mist.height, plain.height),
                ("floor", mist.floor, plain.floor),
                ("forward", mist.forward, plain.forward),
            ] {
                if value != usual {
                    line += &format!(" {name} {}", number(value));
                }
            }
            if mist.color != plain.color {
                line += &format!(" color {}", numbers(&mist.color));
            }
            self.line(&line);
        }
        if world.look != Look::default() {
            self.look(&world.look);
        }
        if world.finish != Finish::default() || world.color_table.is_some() {
            self.finish(world);
        }
        if let Some(parts) = &world.parts {
            let far = match parts.far > 0.0 {
                true => format!(" far {}", number(parts.far)),
                false => String::new(),
            };
            self.line(&format!(
                "parts {} reach {}{far} memory {}",
                number(parts.cell),
                number(parts.reach),
                parts.memory
            ));
        }
        for (name, on) in &world.layers {
            self.line(&format!("layer {name}{}", if *on { "" } else { " off" }));
        }
        if world.remember {
            self.line("remember");
        }
        for size in &world.navigation {
            let mut line = "navigation".to_owned();
            if let Some(name) = &size.name {
                let _ = write!(line, " {name}");
            }
            let _ = write!(
                line,
                " radius {} height {} climb {} slope {}",
                number(size.radius),
                number(size.height),
                number(size.climb),
                number(size.slope)
            );
            if let Some(cell) = size.cell {
                let _ = write!(line, " cell {}", number(cell));
            }
            self.line(&line);
        }
        for (name, cost) in &world.nav_areas {
            self.line(&format!("nav-area {name} cost {}", number(*cost)));
        }
        self.values("property", &world.properties);
    }

    fn terrain(&mut self, terrain: &Terrain) {
        self.start("terrain");
        self.line(&format!("size {}", number(terrain.size)));
        self.line(&format!("height-scale {}", number(terrain.height_scale)));
        self.line(&format!("surface {}", terrain.surface));
        if let Some(file) = &terrain.file {
            self.line(&format!("file {file}"));
        }
        for stamp in &terrain.stamps {
            self.line(&format!(
                "stamp {} radius {} raise {}",
                numbers(&stamp.center),
                number(stamp.radius),
                number(stamp.delta_y)
            ));
        }
        if let Some(field) = &terrain.heightfield {
            self.line(&format!("heights {} {}", field.ncols, field.nrows));
            for (index, row) in field.heights.chunks(field.ncols).enumerate() {
                self.line(&format!("row {index} {}", numbers(row)));
            }
        }
        for layer in &terrain.layers {
            let mut line = format!(
                "layer {} tile {} color {} roughness {}",
                layer.name,
                number(layer.tile),
                numbers(&layer.color),
                number(layer.roughness)
            );
            for (word, asset) in [("texture", &layer.texture), ("normal", &layer.normal)] {
                if let Some(asset) = asset {
                    let _ = write!(line, " {word} {asset}");
                }
            }
            if let Some(material) = &layer.material {
                let _ = write!(line, " material {material}");
            }
            // Only what is not as usual.
            if layer.friction != GroundLayer::FRICTION {
                let _ = write!(line, " friction {}", number(layer.friction));
            }
            if layer.bounce != 0.0 {
                let _ = write!(line, " bounce {}", number(layer.bounce));
            }
            if let Some(grip) = layer.grip {
                let _ = write!(line, " grip {}", number(grip));
            }
            let names = [&layer.step, &layer.hit, &layer.dust];
            for (word, asset) in ["step", "hit", "dust"].into_iter().zip(names) {
                if let Some(asset) = asset {
                    let _ = write!(line, " {word} {asset}");
                }
            }
            self.line(&line);
        }
        for plant in &terrain.plants {
            self.line(&plant.write());
        }
        for clearing in &terrain.clearings {
            self.line(&clearing.write());
        }
        if let Some(mix) = &terrain.mix {
            self.line(&format!("mix {} {}", mix.ncols, mix.nrows));
            let row = mix.ncols * terrain.layers.len();
            for (index, row) in mix.shares.chunks(row.max(1)).enumerate() {
                self.line(&format!("mix-row {index} {}", hex(row)));
            }
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    let digit = |n: u8| char::from(b"0123456789abcdef"[usize::from(n)]);
    bytes
        .iter()
        .flat_map(|&byte| [digit(byte >> 4), digit(byte & 15)])
        .collect()
}

fn collider_line(collider: &Collider) -> String {
    let mut line = match &collider.shape {
        Shape::Box(size) => format!("collider box {}", numbers(size)),
        Shape::Sphere { radius } => format!("collider sphere {}", number(radius)),
        Shape::Capsule { radius, height } => {
            format!("collider capsule {}", numbers(&[*radius, *height]))
        }
        Shape::Mesh(asset) => format!("collider mesh {asset}"),
    };
    match collider.body {
        Body::Static => line.push_str(" static"),
        Body::Dynamic { mass } => {
            let _ = write!(line, " dynamic {}", number(mass));
        }
        Body::Kinematic => line.push_str(" kinematic"),
        Body::Character { mass } => {
            let _ = write!(line, " character {}", number(mass));
        }
        Body::Sensor => line.push_str(" sensor"),
    }
    let _ = write!(
        line,
        " friction {} bounce {}",
        number(collider.friction),
        number(collider.bounce)
    );
    if collider.offset != [0.0; 3] {
        let _ = write!(line, " offset {}", numbers(&collider.offset));
    }
    line
}

// ---------------------------------------------------------------- reading

enum Token<'a> {
    Word(&'a str),
    Text(String),
}

pub(super) struct Line<'a> {
    number: usize,
    tokens: std::iter::Peekable<std::vec::IntoIter<Token<'a>>>,
    /// The words that this line could have so far, in their order, to explain one that is left over.
    asked: Vec<Asked>,
}

struct Asked {
    word: &'static str,
    /// It can only be there instead of the one before it.
    or: bool,
    /// The word that was there, this one or another one that excludes it.
    found: Option<&'static str>,
}

pub(super) type Read<T> = Result<T, LevelError>;

impl<'a> Line<'a> {
    pub(super) fn new(number: usize, raw: &'a str) -> Read<Self> {
        let mut tokens = Vec::new();
        let mut rest = raw;
        loop {
            rest = rest.trim_start_matches([' ', '\t']);
            if rest.is_empty() || rest.starts_with('#') {
                break;
            }
            if rest.starts_with('"') {
                let end = closing_quote(rest).ok_or_else(|| {
                    LevelError::Malformed(format!("line {number}: a quote is not closed"))
                })?;
                let (literal, after) = rest.split_at(end);
                let text = parse_json(literal)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .ok_or_else(|| {
                        LevelError::Malformed(format!("line {number}: {literal} is not valid text"))
                    })?;
                if !(after.is_empty() || after.starts_with([' ', '\t'])) {
                    return Err(LevelError::Malformed(format!(
                        "line {number}: put a space after {literal}"
                    )));
                }
                tokens.push(Token::Text(text));
                rest = after;
            } else {
                let end = rest.find([' ', '\t']).unwrap_or(rest.len());
                let (word, after) = rest.split_at(end);
                tokens.push(Token::Word(word));
                rest = after;
            }
        }
        Ok(Self {
            number,
            tokens: tokens.into_iter().peekable(),
            asked: Vec::new(),
        })
    }

    pub(super) fn error(&self, message: impl std::fmt::Display) -> LevelError {
        LevelError::Malformed(format!("line {}: {message}", self.number))
    }

    pub(super) fn word(&mut self, what: &str) -> Read<&'a str> {
        match self.tokens.next() {
            Some(Token::Word(word)) => Ok(word),
            Some(Token::Text(_)) => {
                Err(self.error(format!("{what} must be written without quotes")))
            }
            None => Err(self.error(format!("{what} is missing"))),
        }
    }

    pub(super) fn name(&mut self, what: &str) -> Read<String> {
        self.word(what).map(str::to_owned)
    }

    pub(super) fn text(&mut self, what: &str) -> Read<String> {
        match self.tokens.next() {
            Some(Token::Text(text)) => Ok(text),
            Some(Token::Word(_)) => Err(self.error(format!("{what} must be in quotes"))),
            None => Err(self.error(format!("{what} is missing"))),
        }
    }

    pub(super) fn parse<T: FromStr>(&mut self, what: &str) -> Read<T> {
        let word = self.word(what)?;
        word.parse()
            .map_err(|_| self.error(format!("{what} cannot be `{}`", word.escape_debug())))
    }

    /// Accepts every float Rust does. Validation refuses the ones that are not finite.
    pub(super) fn floats<const N: usize>(&mut self, what: &str) -> Read<[f32; N]> {
        let mut out = [0.0; N];
        for slot in &mut out {
            *slot = self.parse(what)?;
        }
        Ok(out)
    }

    /// The next word has to be `word`.
    pub(super) fn keyword(&mut self, word: &'static str) -> Read<()> {
        if self.take(word) {
            Ok(())
        } else {
            let instead = match self.tokens.peek() {
                Some(Token::Word(found)) => format!(", not `{}`", found.escape_debug()),
                _ => String::new(),
            };
            Err(self.error(format!("`{word}` is expected here{instead}")))
        }
    }

    pub(super) fn has_more(&mut self) -> bool {
        self.tokens.peek().is_some()
    }

    /// Takes the next word if it is `word`.
    pub(super) fn take(&mut self, word: &'static str) -> bool {
        self.choose([word]).is_some()
    }

    /// Takes the next word if it is one of these, of which a line has one at most.
    pub(super) fn choose<const N: usize>(
        &mut self,
        words: [&'static str; N],
    ) -> Option<&'static str> {
        let next = self.tokens.peek();
        let is_next = |word: &&str| matches!(next, Some(Token::Word(found)) if found == word);
        let found = words.into_iter().find(is_next);
        if found.is_some() {
            self.tokens.next();
        }
        for (index, word) in words.into_iter().enumerate() {
            let or = index > 0;
            self.asked.push(Asked { word, or, found });
        }
        found
    }

    /// Why this word is left over, after everything that the line can have was read.
    fn left_over(&self, word: &str) -> String {
        let shown = word.escape_debug();
        let mut order = String::new();
        for Asked { word, or, .. } in &self.asked {
            let word = format!("`{word}`");
            if !order.contains(&word) {
                order.push_str(match *or {
                    _ if order.is_empty() => "",
                    true => " or ",
                    false => ", ",
                });
                order.push_str(&word);
            }
        }
        let found = |asked: &&Asked| asked.word == word && asked.found.is_some();
        let asked = self.asked.iter().find(found);
        match asked.or_else(|| self.asked.iter().find(|asked| asked.word == word)) {
            None if order.is_empty() => format!("`{shown}` was not expected here"),
            None => format!(
                "`{shown}` was not expected here; this line can have {order}, in this order"
            ),
            Some(Asked { found: None, .. }) => {
                format!("`{shown}` comes too late; the order in this line is {order}")
            }
            Some(Asked {
                found: Some(other), ..
            }) if *other != word => format!("a line has either `{other}` or `{shown}`, not both"),
            Some(_) => format!("`{shown}` is given twice"),
        }
    }

    pub(super) fn end(mut self) -> Read<()> {
        match self.tokens.next() {
            None => Ok(()),
            Some(Token::Word(word)) => Err(self.error(self.left_over(word))),
            Some(Token::Text(text)) => Err(self.error(format!("{text:?} was not expected here"))),
        }
    }

    fn value(&mut self) -> Read<Value> {
        Ok(match self.word("a type")? {
            "bool" => Value::Bool(self.parse("a bool")?),
            "number" => Value::Number(self.parse("a number")?),
            "text" => Value::Text(self.text("a text value")?),
            "vec3" => Value::Vec3(self.floats("a vec3")?),
            "entity" => Value::Entity(self.parse("an entity id")?),
            "asset" => Value::Asset(self.name("an asset name")?),
            other => {
                let message = format!(
                    "`{}` is not a type (bool, number, text, vec3, entity or asset)",
                    other.escape_debug()
                );
                return Err(self.error(message));
            }
        })
    }

    fn insert_value(&mut self, into: &mut BTreeMap<String, Value>) -> Read<()> {
        let key = self.name("a name")?;
        let value = self.value()?;
        if into.contains_key(&key) {
            return Err(self.error(format!("`{key}` is given twice")));
        }
        into.insert(key, value);
        Ok(())
    }
}

/// Byte position just after the closing quote of a literal that starts with one.
fn closing_quote(text: &str) -> Option<usize> {
    let mut escaped = false;
    for (at, c) in text.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Some(at + 1),
            _ => {}
        }
    }
    None
}

/// The block that indented lines belong to.
enum Block {
    /// Only at the top of the file, before the first block.
    None,
    World,
    Terrain(Box<Terrain>, Option<Rows>, Option<MixRows>),
    Asset(String, Asset),
    Prefab(String),
    Node(String, u32, Box<PrefabNode>),
    Entity(u64, Box<Entity>),
}

struct Rows {
    columns: usize,
    rows: usize,
    heights: Vec<f32>,
}

struct MixRows {
    columns: usize,
    rows: usize,
    shares: Vec<u8>,
}

struct Reader {
    doc: LevelDocument,
    block: Block,
    /// Lines of the current block that may appear only once.
    seen: BTreeSet<String>,
    /// The lines of the current entity that say what it is made of.
    said: String,
    /// What entities are made of, by those lines. Many are the same, and share it.
    alike: HashMap<String, Arc<Components>>,
    named: bool,
    has_world: bool,
}

fn breakable(line: &mut Line<'_>) -> Read<Breakable> {
    let pattern = match line.word("how it breaks")? {
        "chunks" => BreakPattern::Chunks(line.parse("how many chunks")?),
        "shards" => BreakPattern::Shards(line.parse("how many shards")?),
        "planks" => {
            let [width, length] = line.floats("the width and length of a plank")?;
            BreakPattern::Planks { width, length }
        }
        "bricks" => BreakPattern::Bricks(line.floats("the size of a brick")?),
        other => {
            return Err(line.error(format!(
                "`{}` is not a way to break (chunks, shards, planks or bricks)",
                other.escape_debug()
            )));
        }
    };
    let mut out = Breakable::new(pattern);
    if line.take("again") {
        out.again = line.parse("how many smaller pieces")?;
    }
    if line.take("strength") {
        out.strength = line.parse("a strength")?;
    }
    if line.take("density") {
        out.density = line.parse("a density")?;
    }
    if line.take("bears") {
        out.bears = Some(line.parse("what it bears")?);
    }
    if line.take("held") {
        let word = line.word("what holds it")?;
        let held = Held::ALL.into_iter().find(|held| held.as_str() == word);
        out.held = held.ok_or_else(|| {
            line.error(format!(
                "`{}` is not a way to be held (loose, bottom, top or edges)",
                word.escape_debug()
            ))
        })?;
    }
    if line.take("seed") {
        out.seed = line.parse("a seed")?;
    }
    if line.take("inside") {
        out.inside = Some(line.name("a texture asset")?);
    }
    if line.take("color") {
        out.inside_color = line.floats("a colour")?;
    }
    if line.take("dust") {
        out.dust = Some(line.name("an effect asset")?);
    }
    if line.take("sound") {
        out.sound = Some(line.name("a sound asset or event")?);
    }
    Ok(out)
}

/// The materials that a model wears in place of its own.
fn materials(line: &mut Line<'_>) -> Read<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    while line.take("material") {
        let asset = line.name("a material asset")?;
        let part = match line.take("on") {
            true => line.text("the name of a material of the model")?,
            false => String::new(),
        };
        if out.insert(part, asset).is_some() {
            return Err(line.error("the model has two materials for the same part".to_owned()));
        }
    }
    Ok(out)
}

/// Reads one component line. Returns `false` if `key` is no component.
fn component(key: &str, line: &mut Line<'_>, c: &mut Components) -> Read<bool> {
    match key {
        "model" => {
            c.model = Some(Model {
                asset: line.name("a model asset")?,
                animation: match line.choose(["animation", "graph"]) {
                    Some("animation") => Some(Animation::Clip(line.text("a clip name")?)),
                    Some(_) => Some(Animation::Graph(line.name("an animation asset")?)),
                    None => None,
                },
                materials: materials(line)?,
            });
        }
        "collider" => c.collider = Some(collider(line)?),
        "breakable" => c.breakable = Some(breakable(line)?),
        "light" => {
            let kind = match line.word("a light type")? {
                "directional" => LightKind::Directional,
                "point" => LightKind::Point {
                    range: line.parse("a range")?,
                },
                "spot" => {
                    let [range, inner, outer] = line.floats("range, inner and outer angle")?;
                    LightKind::Spot {
                        range,
                        inner,
                        outer,
                    }
                }
                other => {
                    return Err(line.error(format!(
                        "`{}` is not a light type (directional, point or spot)",
                        other.escape_debug()
                    )));
                }
            };
            let mut light = Light {
                kind,
                color: [1.0; 3],
                intensity: 1.0,
                size: Light::SIZE,
                shadows: false,
            };
            if line.take("color") {
                light.color = line.floats("a colour")?;
            }
            if line.take("intensity") {
                light.intensity = line.parse("an intensity")?;
            }
            if light.kind != LightKind::Directional && line.take("size") {
                light.size = line.parse("a size")?;
            }
            light.shadows = line.take("shadows");
            c.light = Some(light);
        }
        "effect" => {
            let mut effect = Effect::new(line.name("an effect asset")?);
            for (word, slot) in [
                ("amount", &mut effect.amount),
                ("size", &mut effect.size),
                ("speed", &mut effect.speed),
            ] {
                if line.take(word) {
                    *slot = line.parse(word)?;
                }
            }
            if line.take("tint") {
                effect.tint = line.floats("a tint")?;
            }
            c.effect = Some(effect);
        }
        "decal" => {
            let mut decal = Decal::new(line.name("a decal asset")?);
            if line.take("size") {
                decal.size = line.parse("a size")?;
            }
            if line.take("picture") {
                decal.picture = line.parse("the number of a picture")?;
            }
            if line.take("tint") {
                decal.tint = line.floats("a tint")?;
            }
            c.decal = Some(decal);
        }
        "sound" => {
            let mut sound = Sound {
                asset: line.name("a sound asset or event")?,
                event: None,
                volume: 1.0,
                pitch: 1.0,
                range: 0.0,
                looping: false,
                autoplay: false,
            };
            if line.take("event") {
                sound.event = Some(line.text("an event name")?);
            }
            for (word, slot) in [
                ("volume", &mut sound.volume),
                ("pitch", &mut sound.pitch),
                ("range", &mut sound.range),
            ] {
                if line.take(word) {
                    *slot = line.parse(word)?;
                }
            }
            sound.looping = line.take("loop");
            sound.autoplay = line.take("autoplay");
            c.sound = Some(sound);
        }
        "reverb" => {
            let shape = zone_shape(line)?;
            let mut reverb = ReverbZone {
                shape,
                ..ReverbZone::default()
            };
            for (word, slot) in [
                ("decay", &mut reverb.decay),
                ("damping", &mut reverb.damping),
                ("wet", &mut reverb.wet),
                ("send", &mut reverb.send),
                ("fade", &mut reverb.fade),
            ] {
                if line.take(word) {
                    *slot = line.parse(word)?;
                }
            }
            if line.take("priority") {
                reverb.priority = line.parse("a priority")?;
            }
            c.reverb = Some(reverb);
        }
        "finish" => {
            let mut zone = FinishZone {
                shape: zone_shape(line)?,
                ..FinishZone::default()
            };
            if line.take("fade") {
                zone.fade = line.parse("a fade")?;
            }
            if line.take("priority") {
                zone.priority = line.parse("a priority")?;
            }
            take_finish(line, &mut zone.finish)?;
            c.finish = Some(zone);
        }
        "camera" => {
            let mut camera = Camera::default();
            for (word, slot) in [
                ("fov", &mut camera.fov),
                ("near", &mut camera.near),
                ("far", &mut camera.far),
            ] {
                if line.take(word) {
                    *slot = line.parse(word)?;
                }
            }
            if line.take("focus") {
                camera.focus = Some(line.parse("a distance")?);
            }
            if line.take("stop") {
                camera.stop = line.parse("a stop")?;
            }
            if line.take("blades") {
                camera.blades = line.parse("a number of blades")?;
            }
            camera.active = line.take("active");
            c.camera = Some(camera);
        }
        "walker" => {
            line.keyword("speed")?;
            let mut walker = Walker::new(line.parse("a speed")?);
            if line.take("acceleration") {
                walker.acceleration = line.parse("an acceleration")?;
            }
            if line.take("priority") {
                walker.priority = line.parse("a priority from 0 to 255")?;
            }
            if line.take("size") {
                walker.size = Some(line.name("a navigation size")?);
            }
            c.walker = Some(walker);
        }
        "nav-link" => {
            line.keyword("end")?;
            let mut link = NavLink {
                end: line.floats("where it leads")?,
                one_way: line.take("one-way"),
                area: None,
                cost: 0.0,
            };
            if line.take("area") {
                link.area = Some(line.name("an area name")?);
            }
            if line.take("cost") {
                link.cost = line.parse("a cost")?;
            }
            c.nav_link = Some(link);
        }
        "nav-volume" => {
            line.keyword("box")?;
            let size = line.floats("a box size")?;
            let area = match line.choose(["area", "blocked"]) {
                Some("area") => Some(line.name("an area name")?),
                Some(_) => None,
                None => {
                    return Err(
                        line.error("a volume needs `area NAME` or `blocked` after its size")
                    );
                }
            };
            c.nav_volume = Some(NavVolume { size, area });
        }
        "joint" => c.joint = Some(Joint::read(line)?),
        "falling" => c.falling = Some(Falling::read(line)?),
        "vehicle" => c.vehicle = Some(Vehicle::read(line)?),
        "wheel" => c.wheel = Some(Wheel::read(line)?),
        "ragdoll" => c.ragdoll = Some(Ragdoll::read(line)?),
        "parent-joint" => c.parent_joint = Some(line.text("the name of a joint")?),
        "grip" => grip(line, &mut c.grips)?,
        "path" => c.path = Some(Path::read(line)?),
        "rides" => c.rides = Some(Rides::read(line)?),
        "water" => c.water = Some(Water::read(line)?),
        "sequence" => c.sequence = Some(Sequence::read(line)?),
        "spawn" => c.spawn = Some(line.name("a spawn group")?),
        "mind" => c.mind = Some(line.name("a mind asset")?),
        "senses" => c.senses = Some(Senses::read(line)?),
        "script" => {
            c.script = Some(Script {
                asset: line.name("a script asset")?,
                params: BTreeMap::new(),
            });
        }
        "hidden" => c.hidden = true,
        "tags" => {
            while line.has_more() {
                let tag = line.name("a tag")?;
                if !c.tags.insert(tag.clone()) {
                    return Err(line.error(format!("tag `{tag}` is given twice")));
                }
            }
            if c.tags.is_empty() {
                return Err(line.error("a tag is missing"));
            }
        }
        "property" => line.insert_value(&mut c.properties)?,
        _ => return part(key, line, &mut c.path),
    }
    Ok(true)
}

fn collider(line: &mut Line<'_>) -> Read<Collider> {
    let shape = match line.word("a shape")? {
        "box" => Shape::Box(line.floats("a box size")?),
        "sphere" => Shape::Sphere {
            radius: line.parse("a radius")?,
        },
        "capsule" => {
            let [radius, height] = line.floats("a radius and a height")?;
            Shape::Capsule { radius, height }
        }
        "mesh" => Shape::Mesh(line.name("a model asset")?),
        other => {
            return Err(line.error(format!(
                "`{}` is not a shape (box, sphere, capsule or mesh)",
                other.escape_debug()
            )));
        }
    };
    let body = match line.word("a body type")? {
        "static" => Body::Static,
        "dynamic" => Body::Dynamic {
            mass: line.parse("a mass")?,
        },
        "kinematic" => Body::Kinematic,
        "character" => Body::Character {
            mass: line.parse("a mass")?,
        },
        "sensor" => Body::Sensor,
        other => {
            return Err(line.error(format!(
                "`{}` is not a body type (static, dynamic, kinematic, character or sensor)",
                other.escape_debug()
            )));
        }
    };
    let mut collider = Collider::new(shape, body);
    if line.take("friction") {
        collider.friction = line.parse("a friction")?;
    }
    if line.take("bounce") {
        collider.bounce = line.parse("a bounce")?;
    }
    if line.take("offset") {
        collider.offset = line.floats("an offset")?;
    }
    Ok(collider)
}

/// Reads a rotation as a quaternion, or as degrees around x, then y, then z.
fn rotation(key: &str, line: &mut Line<'_>) -> Read<Option<Quat>> {
    Ok(match key {
        "rotation" => Some(Quat::from_xyzw(line.floats("a quaternion")?)),
        "rotation-degrees" => {
            let [x, y, z] = line.floats::<3>("three angles")?.map(f32::to_radians);
            Some(Quat::from_euler_xyz(x, y, z))
        }
        _ => None,
    })
}

fn placement(key: &str, line: &mut Line<'_>, t: &mut Transform) -> Read<bool> {
    match key {
        "position" => t.translation = Vec3::from_array(line.floats("a position")?),
        "scale" => t.scale = Vec3::from_array(line.floats("a scale")?),
        _ => match rotation(key, line)? {
            Some(q) => t.rotation = q,
            None => return Ok(false),
        },
    }
    Ok(true)
}

/// Adds a `param` line to the script given above it.
fn param(line: &mut Line<'_>, script: &mut Option<Script>) -> Read<()> {
    match script {
        Some(script) => line.insert_value(&mut script.params),
        None => Err(line.error("`param` needs a `script` line above it")),
    }
}

fn override_line(line: &mut Line<'_>, key: &str, change: &mut Override) -> Read<bool> {
    match key {
        "position" => change.position = Some(line.floats("a position")?),
        "scale" => change.scale = Some(line.floats("a scale")?),
        "param" => line.insert_value(&mut change.params)?,
        "role" => role(line, &mut change.set.sequence)?,
        "without" => {
            let word = line.word("a component")?;
            let kind = ComponentKind::ALL
                .into_iter()
                .find(|kind| kind.as_str() == word)
                .ok_or_else(|| line.error(format!("`{}` is no component", word.escape_debug())))?;
            if !change.remove.insert(kind) {
                return Err(line.error(format!("`without {word}` is given twice")));
            }
        }
        _ => match rotation(key, line)? {
            Some(q) => change.rotation = Some(q),
            None => return component(key, line, &mut change.set),
        },
    }
    Ok(true)
}

/// `rotation-degrees` is another way to write `rotation`, so the two count as one.
fn once_key(key: &str) -> &str {
    key.strip_suffix("-degrees").unwrap_or(key)
}

fn repeats(key: &str) -> bool {
    matches!(
        key,
        "property"
            | "param"
            | "role"
            | "grip"
            | "point"
            | "along"
            | "override"
            | "stamp"
            | "row"
            | "layer"
            | "plant"
            | "clear"
            | "mix-row"
            | "without"
            | "navigation"
            | "nav-area"
    )
}

/// The rest of an `asset` line: its name, and the entry without size and hash.
pub(super) fn asset_line(line: &mut Line<'_>) -> Read<(String, Asset)> {
    let name = line.name("an asset name")?;
    let word = line.word("an asset kind")?;
    let kind = AssetKind::ALL
        .into_iter()
        .find(|kind| kind.as_str() == word)
        .ok_or_else(|| line.error(format!("`{}` is no asset kind", word.escape_debug())))?;
    let path = line.text("the asset path")?;
    let asset = Asset {
        kind,
        path,
        sha256: String::new(),
        bytes: 0,
    };
    Ok((name, asset))
}

impl Reader {
    fn line(&mut self, number: usize, raw: &str) -> Read<()> {
        let mut line = Line::new(number, raw)?;
        if line.tokens.peek().is_none() {
            return Ok(());
        }
        let key = line.word("a keyword")?;
        if self.open_block(key, &mut line)? {
            return line.end();
        }
        if !repeats(key) && !self.seen.insert(once_key(key).to_owned()) {
            return Err(line.error(format!("`{}` is given twice", key.escape_debug())));
        }
        let known = match &mut self.block {
            Block::None => {
                return Err(line.error(format!(
                    "`{}` does not start a block (level, world, terrain, asset, prefab, node or entity)",
                    key.escape_debug()
                )));
            }
            Block::World => world_line(key, &mut line, &mut self.doc.world)?,
            Block::Terrain(terrain, rows, mix) => {
                terrain_line(key, &mut line, terrain, rows)?
                    || ground_line(key, &mut line, terrain, mix)?
            }
            Block::Asset(_, asset) => match key {
                "sha256" => {
                    asset.sha256 = line.name("a SHA-256")?;
                    true
                }
                "bytes" => {
                    asset.bytes = line.parse("a size")?;
                    true
                }
                _ => false,
            },
            Block::Prefab(_) => return Err(line.error("start a `node` first")),
            Block::Node(_, _, node) => match key {
                "parent" => {
                    node.parent = Some(line.parse("a node id")?);
                    true
                }
                "param" => {
                    let components = Arc::make_mut(&mut node.components);
                    param(&mut line, &mut components.script)?;
                    true
                }
                "role" => {
                    let components = Arc::make_mut(&mut node.components);
                    role(&mut line, &mut components.sequence)?;
                    true
                }
                _ => {
                    placement(key, &mut line, &mut node.transform)?
                        || component(key, &mut line, Arc::make_mut(&mut node.components))?
                }
            },
            Block::Entity(_, entity) => {
                if !of_its_own(key) {
                    self.said.push_str(raw);
                    self.said.push('\n');
                }
                entity_line(key, &mut line, entity, &mut self.seen)?
            }
        };
        if !known {
            return Err(line.error(format!("`{}` is not known here", key.escape_debug())));
        }
        line.end()
    }

    /// Starts a new block if `key` names one.
    fn open_block(&mut self, key: &str, line: &mut Line<'_>) -> Read<bool> {
        let next = match key {
            "level" => {
                if self.named {
                    return Err(line.error("`level` is given twice"));
                }
                self.named = true;
                self.doc.name = line.text("the level name")?;
                Block::None
            }
            "world" => {
                if self.has_world {
                    return Err(line.error("`world` is given twice"));
                }
                self.has_world = true;
                // What the file leaves out is absent, not a default sun.
                self.doc.world.sun = None;
                Block::World
            }
            "terrain" => {
                Block::Terrain(Box::new(Terrain::flat(self.doc.world.size[0])), None, None)
            }
            "asset" => {
                let (name, asset) = asset_line(line)?;
                Block::Asset(name, asset)
            }
            "prefab" => {
                let name = line.name("a prefab name")?;
                self.close_block()?;
                if self.doc.prefabs.contains_key(&name) {
                    return Err(line.error(format!("prefab `{name}` is given twice")));
                }
                self.doc.prefabs.insert(name.clone(), Prefab::default());
                Block::Prefab(name)
            }
            "node" => {
                let prefab = match &self.block {
                    Block::Prefab(name) | Block::Node(name, _, _) => name.clone(),
                    _ => return Err(line.error("`node` is only possible inside a prefab")),
                };
                let id = line.parse("a node id")?;
                let node = PrefabNode {
                    name: line.text("the node name")?,
                    parent: None,
                    transform: Transform::IDENTITY,
                    components: Arc::default(),
                };
                Block::Node(prefab, id, Box::new(node))
            }
            "entity" => {
                let id = line.parse("an entity id")?;
                let name = line.text("the entity name")?;
                Block::Entity(id, Box::new(Entity::new(name, Components::default())))
            }
            _ => return Ok(false),
        };
        self.close_block()?;
        self.block = next;
        self.seen.clear();
        Ok(true)
    }

    /// Moves the finished block into the document.
    fn close_block(&mut self) -> Read<()> {
        let twice = |what: String| Err(LevelError::Malformed(format!("{what} is given twice")));
        match std::mem::replace(&mut self.block, Block::None) {
            Block::None | Block::World | Block::Prefab(_) => {}
            Block::Terrain(mut terrain, rows, mix) => {
                if let Some(rows) = rows {
                    if rows.heights.len() != rows.columns * rows.rows {
                        return Err(LevelError::Malformed(format!(
                            "the terrain has {} of its {} height rows",
                            rows.heights.len() / rows.columns,
                            rows.rows
                        )));
                    }
                    terrain.heightfield = Some(TerrainHeightfield {
                        ncols: rows.columns,
                        nrows: rows.rows,
                        heights: rows.heights,
                    });
                }
                if let Some(mix) = mix {
                    let row = mix.columns * terrain.layers.len();
                    if mix.shares.len() != row * mix.rows {
                        return Err(LevelError::Malformed(format!(
                            "the terrain has {} of its {} mix rows",
                            mix.shares.len() / row,
                            mix.rows
                        )));
                    }
                    terrain.mix = Some(LayerMix {
                        ncols: mix.columns,
                        nrows: mix.rows,
                        shares: mix.shares,
                    });
                }
                if self.doc.terrain.replace(*terrain).is_some() {
                    return twice("terrain".to_owned());
                }
            }
            Block::Asset(name, asset) => {
                let what = format!("asset `{name}`");
                if self.doc.assets.insert(name, asset).is_some() {
                    return twice(what);
                }
            }
            Block::Node(prefab, id, node) => {
                let nodes = &mut self.doc.prefabs.entry(prefab).or_default().nodes;
                if nodes.insert(id, *node).is_some() {
                    return twice(format!("prefab node {id}"));
                }
            }
            Block::Entity(id, mut entity) => {
                let said = std::mem::take(&mut self.said);
                if let Content::Own(components) = &mut entity.content {
                    let alike = self.alike.entry(said);
                    *components = alike.or_insert_with(|| components.clone()).clone();
                }
                if self.doc.entities.insert(id, *entity).is_some() {
                    return twice(format!("entity {id}"));
                }
            }
        }
        Ok(())
    }
}

fn world_line(key: &str, line: &mut Line<'_>, world: &mut WorldSettings) -> Read<bool> {
    match key {
        "size" => world.size = line.floats("a size")?,
        "gravity" => world.gravity = line.floats("a gravity")?,
        "wind" => world.wind = line.floats("a wind")?,
        "sky-top" => world.sky.top = line.floats("a colour")?,
        "sky-horizon" => world.sky.horizon = line.floats("a colour")?,
        "sky-ambient" => world.sky.ambient = line.parse("a strength")?,
        "bounce" => world.sky.bounce = line.parse("a strength")?,
        "mirrors" => world.sky.mirrors = line.parse("a strength")?,
        "sky-air" => {
            let mut air = Air {
                dust: line.parse("an amount of dust")?,
                ..Air::default()
            };
            if line.take("density") {
                air.density = line.parse("an amount of air")?;
            }
            if line.take("clouds") {
                air.clouds = line.parse("a share")?;
            }
            if line.take("clouds-from") {
                air.clouds_from = line.parse("a number of metres")?;
            }
            if line.take("clouds-high") {
                air.clouds_high = line.parse("a number of metres")?;
            }
            if line.take("ice") {
                air.ice = line.parse("a share")?;
            }
            if line.take("above") {
                air.above = line.parse("a number of metres")?;
            }
            if line.take("stars") {
                air.stars = line.parse("a strength")?;
            }
            if line.take("land") {
                air.land = line.floats("a colour")?;
            }
            air.moon = Moon::read(line)?;
            world.sky.air = Some(air);
        }
        "sky-texture" => world.sky.texture = Some(line.name("a texture asset")?),
        "sun" => {
            let mut sun = Sun {
                direction: line.floats("a direction")?,
                shadows: false,
                ..Sun::default()
            };
            if line.take("color") {
                sun.color = line.floats("a colour")?;
            }
            if line.take("intensity") {
                sun.intensity = line.parse("an intensity")?;
            }
            sun.shadows = line.take("shadows");
            world.sun = Some(sun);
        }
        "fog" => {
            let mut fog = Fog {
                color: line.floats("a colour")?,
                density: 0.01,
                start: 0.0,
            };
            if line.take("density") {
                fog.density = line.parse("a density")?;
            }
            if line.take("start") {
                fog.start = line.parse("a distance")?;
            }
            world.fog = Some(fog);
        }
        "look" => {
            let mut look = Look::default();
            let name = line.word("a curve")?;
            let known = Curve::ALL.iter().find(|(_, known)| *known == name);
            let Some((curve, _)) = known else {
                let names = Curve::ALL.map(|(_, name)| name).join(", ");
                return Err(line.error(format!("a curve is one of {names}")));
            };
            look.curve = *curve;
            if line.take("exposure") {
                look.exposure = line.parse("a number of stops")?;
            }
            if line.take("white") {
                look.white = line.parse("a temperature in kelvin")?;
            }
            if line.take("adapt") {
                look.adapt = line.parse("a share")?;
            }
            if line.take("stops") {
                look.stops = line.floats("a number of stops")?;
            }
            if line.take("even") {
                look.even = line.floats("a share")?;
            }
            world.look = look;
        }
        "finish" => {
            let mut finish = Finish::default();
            if line.take("colors") {
                world.color_table = Some(line.name("a color table")?);
            }
            take_finish(line, &mut finish)?;
            world.finish = finish;
        }
        "mist" => {
            let mut mist = Mist {
                density: line.parse("a density")?,
                ..Mist::default()
            };
            if line.take("height") {
                mist.height = line.parse("a height")?;
            }
            if line.take("floor") {
                mist.floor = line.parse("a height")?;
            }
            if line.take("forward") {
                mist.forward = line.parse("a share")?;
            }
            if line.take("color") {
                mist.color = line.floats("a colour")?;
            }
            world.mist = Some(mist);
        }
        "parts" => {
            let mut parts = Parts::new(line.parse("a cell size")?);
            if line.take("reach") {
                parts.reach = line.parse("a distance")?;
            }
            if line.take("far") {
                parts.far = line.parse("a distance")?;
            }
            if line.take("memory") {
                parts.memory = line.parse("a number of MiB")?;
            }
            world.parts = Some(parts);
        }
        "layer" => {
            let name = line.name("a layer name")?;
            let on = !line.take("off");
            if world.layers.insert(name.clone(), on).is_some() {
                return Err(line.error(format!("layer `{name}` is given twice")));
            }
        }
        "remember" => world.remember = true,
        "navigation" => {
            let name = if line.take("radius") {
                None
            } else {
                let name = line.name("`radius` or a name")?;
                line.keyword("radius")?;
                Some(name)
            };
            let radius = line.parse("a radius")?;
            line.keyword("height")?;
            let height = line.parse("a height")?;
            line.keyword("climb")?;
            let climb = line.parse("a step height")?;
            line.keyword("slope")?;
            let slope = line.parse("a slope in degrees")?;
            let cell = if line.take("cell") {
                Some(line.parse("a cell size")?)
            } else {
                None
            };
            world.navigation.push(NavSize {
                name,
                radius,
                height,
                climb,
                slope,
                cell,
            });
        }
        "nav-area" => {
            let name = line.name("an area name")?;
            line.keyword("cost")?;
            let cost = line.parse("a cost")?;
            if world.nav_areas.insert(name.clone(), cost).is_some() {
                return Err(line.error(format!("area `{name}` is given twice")));
            }
        }
        "property" => line.insert_value(&mut world.properties)?,
        _ => return Ok(false),
    }
    Ok(true)
}

fn terrain_line(
    key: &str,
    line: &mut Line<'_>,
    terrain: &mut Terrain,
    rows: &mut Option<Rows>,
) -> Read<bool> {
    match key {
        "size" => terrain.size = line.parse("a size")?,
        "height-scale" => terrain.height_scale = line.parse("a height scale")?,
        "surface" => terrain.surface = line.name("a surface name")?,
        "file" => terrain.file = Some(line.name("a ground asset")?),
        "stamp" => {
            let center = line.floats("a centre")?;
            if !line.take("radius") {
                return Err(line.error("`radius` is missing"));
            }
            let radius = line.parse("a radius")?;
            if !line.take("raise") {
                return Err(line.error("`raise` is missing"));
            }
            terrain.stamps.push(SculptStamp {
                center,
                radius,
                delta_y: line.parse("a height")?,
            });
        }
        "heights" => {
            let columns: usize = line.parse("a column count")?;
            let count: usize = line.parse("a row count")?;
            let sides = 2..=MAX_HEIGHTFIELD_SIDE;
            if !sides.contains(&columns) || !sides.contains(&count) {
                return Err(line.error(format!(
                    "a height field has 2 to {MAX_HEIGHTFIELD_SIDE} columns and rows"
                )));
            }
            *rows = Some(Rows {
                columns,
                rows: count,
                heights: Vec::new(),
            });
        }
        "row" => {
            let index: usize = line.parse("a row number")?;
            let Some(rows) = rows else {
                return Err(line.error("`row` needs a `heights` line above it"));
            };
            let expected = rows.heights.len() / rows.columns;
            if index != expected || index >= rows.rows {
                return Err(line.error(format!(
                    "row {index} is out of order, there are {} rows and {expected} came before",
                    rows.rows
                )));
            }
            for _ in 0..rows.columns {
                rows.heights.push(line.parse("a height")?);
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// The lines about what the ground is made of.
fn ground_line(
    key: &str,
    line: &mut Line<'_>,
    terrain: &mut Terrain,
    mix: &mut Option<MixRows>,
) -> Read<bool> {
    match key {
        "layer" => {
            if mix.is_some() {
                return Err(line.error("every `layer` belongs above `mix`"));
            }
            if terrain.layers.len() == MAX_GROUND_LAYERS {
                return Err(
                    line.error(format!("the ground has at most {MAX_GROUND_LAYERS} layers"))
                );
            }
            let mut layer = GroundLayer::new(line.name("a layer name")?);
            if line.take("tile") {
                layer.tile = line.parse("a size")?;
            }
            if line.take("color") {
                layer.color = line.floats("a colour")?;
            }
            if line.take("roughness") {
                layer.roughness = line.parse("a roughness")?;
            }
            if line.take("texture") {
                layer.texture = Some(line.name("a texture asset")?);
            }
            if line.take("normal") {
                layer.normal = Some(line.name("a texture asset")?);
            }
            if line.take("material") {
                layer.material = Some(line.name("a material asset")?);
            }
            if line.take("friction") {
                layer.friction = line.parse("a friction")?;
            }
            if line.take("bounce") {
                layer.bounce = line.parse("a bounce")?;
            }
            if line.take("grip") {
                layer.grip = Some(line.parse("a grip")?);
            }
            if line.take("step") {
                layer.step = Some(line.name("a sound")?);
            }
            if line.take("hit") {
                layer.hit = Some(line.name("a sound")?);
            }
            if line.take("dust") {
                layer.dust = Some(line.name("an effect asset")?);
            }
            terrain.layers.push(layer);
        }
        "plant" => {
            if terrain.plants.len() == MAX_PLANTS {
                return Err(line.error(format!("a level has at most {MAX_PLANTS} kinds of plants")));
            }
            terrain.plants.push(Plant::read(line)?);
        }
        "clear" => {
            if terrain.clearings.len() == MAX_CLEARINGS {
                return Err(line.error(format!("a level has at most {MAX_CLEARINGS} clearings")));
            }
            terrain.clearings.push(Clearing::read(line)?);
        }
        "mix" => {
            let columns: usize = line.parse("a column count")?;
            let rows: usize = line.parse("a row count")?;
            let sides = 2..=MAX_HEIGHTFIELD_SIDE;
            if !sides.contains(&columns) || !sides.contains(&rows) {
                return Err(line.error(format!(
                    "a mix has 2 to {MAX_HEIGHTFIELD_SIDE} columns and rows"
                )));
            }
            if terrain.layers.is_empty() {
                return Err(line.error("`mix` needs a `layer` line above it"));
            }
            *mix = Some(MixRows {
                columns,
                rows,
                shares: Vec::new(),
            });
        }
        "mix-row" => {
            let index: usize = line.parse("a row number")?;
            let Some(mix) = mix else {
                return Err(line.error("`mix-row` needs a `mix` line above it"));
            };
            let length = mix.columns * terrain.layers.len();
            let expected = mix.shares.len() / length;
            if index != expected || index >= mix.rows {
                return Err(line.error(format!(
                    "mix-row {index} is out of order, there are {} rows and {expected} came before",
                    mix.rows
                )));
            }
            let text = line.word("the shares")?.as_bytes();
            let digit = |byte: u8| char::from(byte).to_digit(16);
            let shares: Option<Vec<u8>> = text
                .chunks(2)
                .map(|pair| match pair {
                    &[high, low] => Some((digit(high)? * 16 + digit(low)?) as u8),
                    _ => None,
                })
                .collect();
            let shares = shares
                .filter(|shares| shares.len() == length)
                .ok_or_else(|| {
                    line.error(format!(
                        "a mix-row has {} hexadecimal digits here",
                        length * 2
                    ))
                })?;
            mix.shares.extend(shares);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Whether a line of an entity is about itself and not about what it is made of.
fn of_its_own(key: &str) -> bool {
    matches!(
        once_key(key),
        "parent" | "always" | "layer" | "position" | "scale" | "rotation"
    )
}

fn entity_line(
    key: &str,
    line: &mut Line<'_>,
    entity: &mut Entity,
    seen: &mut BTreeSet<String>,
) -> Read<bool> {
    match key {
        "parent" => {
            entity.parent = Some(line.parse("an entity id")?);
            return Ok(true);
        }
        "always" => {
            entity.always = true;
            return Ok(true);
        }
        "layer" => {
            if entity.layer.replace(line.name("a layer name")?).is_some() {
                return Err(line.error("`layer` is given twice"));
            }
            return Ok(true);
        }
        "copy-of" => {
            if entity.content != Content::Own(Arc::default()) {
                return Err(line.error("`copy-of` must come before every component"));
            }
            entity.content = Content::Instance(PrefabInstance {
                prefab: line.name("a prefab name")?,
                overrides: BTreeMap::new(),
            });
            return Ok(true);
        }
        _ => {}
    }
    if placement(key, line, &mut entity.transform)? {
        return Ok(true);
    }
    match &mut entity.content {
        Content::Own(components) if key == "param" => {
            param(line, &mut Arc::make_mut(components).script)?;
            Ok(true)
        }
        Content::Own(components) if key == "role" => {
            role(line, &mut Arc::make_mut(components).sequence)?;
            Ok(true)
        }
        Content::Own(components) => component(key, line, Arc::make_mut(components)),
        Content::Instance(instance) if key == "override" => {
            let node: u32 = line.parse("a node id")?;
            let inner = line.word("what to override")?;
            if !repeats(inner) && !seen.insert(format!("{node} {}", once_key(inner))) {
                return Err(line.error(format!(
                    "`override {node} {}` is given twice",
                    inner.escape_debug()
                )));
            }
            let change = instance.overrides.entry(node).or_default();
            if !override_line(line, inner, change)? {
                return Err(line.error(format!("`{}` cannot be overridden", inner.escape_debug())));
            }
            Ok(true)
        }
        Content::Instance(instance) => Err(line.error(format!(
            "this is a copy of `{}`; write `override <node> {} ...` to change it",
            instance.prefab,
            key.escape_debug()
        ))),
    }
}

impl LevelDocument {
    /// Writes the version 2 text. The same document always gives the same text.
    pub fn to_text(&self) -> Result<String, LevelError> {
        self.validate()?;
        let mut w = Writer {
            out: format!("{LEVEL_DOCUMENT_HEADER}\n"),
            prefix: String::new(),
        };
        w.start(&format!("level {}", quoted(&self.name)));
        w.world(&self.world);
        if let Some(terrain) = &self.terrain {
            w.terrain(terrain);
        }
        for (name, asset) in &self.assets {
            w.start(&format!(
                "asset {name} {} {}",
                asset.kind.as_str(),
                quoted(&asset.path)
            ));
            w.line(&format!("sha256 {}", asset.sha256));
            w.line(&format!("bytes {}", asset.bytes));
        }
        for (name, prefab) in &self.prefabs {
            w.start(&format!("prefab {name}"));
            for (id, node) in &prefab.nodes {
                w.prefix = "  ".to_owned();
                w.line(&format!("node {id} {}", quoted(&node.name)));
                w.prefix = "    ".to_owned();
                if let Some(parent) = node.parent {
                    w.line(&format!("parent {parent}"));
                }
                w.transform(&node.transform);
                w.components(&node.components);
            }
        }
        for (id, entity) in &self.entities {
            w.start(&format!("entity {id} {}", quoted(&entity.name)));
            if let Some(parent) = entity.parent {
                w.line(&format!("parent {parent}"));
            }
            w.transform(&entity.transform);
            if entity.always {
                w.line("always");
            }
            if let Some(layer) = &entity.layer {
                w.line(&format!("layer {layer}"));
            }
            match &entity.content {
                Content::Own(components) => w.components(components),
                Content::Instance(instance) => w.instance(instance),
            }
        }
        if w.out.len() > MAX_DOCUMENT_BYTES {
            return Err(LevelError::LimitExceeded(format!(
                "the level would have {} bytes, at most {MAX_DOCUMENT_BYTES} are allowed",
                w.out.len()
            )));
        }
        Ok(w.out)
    }

    /// Reads version 2 text, or version 1 text and converts it. Comments start with `#` and are
    /// not kept.
    pub fn from_text(input: &str) -> Result<Self, LevelError> {
        if input.len() > MAX_DOCUMENT_BYTES {
            return Err(LevelError::LimitExceeded(format!(
                "the level has {} bytes, at most {MAX_DOCUMENT_BYTES} are allowed",
                input.len()
            )));
        }
        let mut lines = input.lines();
        match lines.next() {
            Some(LEVEL_DOCUMENT_HEADER) => {}
            Some(LEVEL_HEADER) => return Self::from_version_1(&PlayableLevel::from_text(input)?),
            Some(other) => {
                if let Some(version) = other
                    .strip_prefix("BSLEVEL ")
                    .and_then(|version| version.parse().ok())
                {
                    return Err(LevelError::UnsupportedVersion(version));
                }
                let start: String = other.chars().take(40).collect();
                return Err(LevelError::InvalidHeader(start.escape_debug().to_string()));
            }
            None => return Err(LevelError::InvalidHeader("the file is empty".to_owned())),
        }
        let mut reader = Reader {
            doc: Self::new("untitled"),
            block: Block::None,
            seen: BTreeSet::new(),
            said: String::new(),
            alike: HashMap::new(),
            named: false,
            has_world: false,
        };
        for (index, raw) in lines.enumerate() {
            reader.line(index + 2, raw)?;
        }
        reader.close_block()?;
        if !reader.named {
            return Err(LevelError::Malformed(
                "the `level \"name\"` line is missing".to_owned(),
            ));
        }
        reader.doc.validate()?;
        Ok(reader.doc)
    }
}

/// The shape of a zone as it stands in a level.
fn zone_words(shape: ZoneShape) -> String {
    match shape {
        ZoneShape::Sphere { radius } => format!("sphere {}", number(radius)),
        ZoneShape::Box(size) => format!("box {}", numbers(&size)),
    }
}

fn zone_shape(line: &mut Line<'_>) -> Read<ZoneShape> {
    Ok(match line.word("the shape of a zone")? {
        "sphere" => ZoneShape::Sphere {
            radius: line.parse("a radius")?,
        },
        "box" => ZoneShape::Box(line.floats("a box size")?),
        other => {
            return Err(line.error(format!(
                "`{}` is not the shape of a zone (sphere or box)",
                other.escape_debug()
            )));
        }
    })
}

/// Adds what is not as usual.
fn finish_words(mut finish: Finish, line: &mut String) {
    let mut usual = Finish::default();
    for ((name, value, _), (_, usual, _)) in finish.numbers().into_iter().zip(usual.numbers()) {
        if value != usual {
            *line += &format!(" {name} {}", number(*value));
        }
    }
    for ((name, color), (_, usual)) in finish.colors().into_iter().zip(usual.colors()) {
        if color != usual {
            *line += &format!(" {name} {}", numbers(color));
        }
    }
}

fn take_finish(line: &mut Line<'_>, finish: &mut Finish) -> Read<()> {
    for (name, slot, _) in finish.numbers() {
        if line.take(name) {
            *slot = line.parse("a number")?;
        }
    }
    for (name, slot) in finish.colors() {
        if line.take(name) {
            *slot = line.floats("a colour")?;
        }
    }
    Ok(())
}
