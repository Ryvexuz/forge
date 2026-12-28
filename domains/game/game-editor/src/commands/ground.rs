//! Commands for the ground: its shape, what it is made of and what grows on it.

use std::f64::consts::FRAC_PI_2;

use foundation::vec::DVec3;
use live_link::land::{MAX_LAND_TILES, TILE};
use live_link::level_document::{
    GroundLayer, LEAST_SOLID_SPACING, LEAST_SPACING, MAX_HEIGHTFIELD_SIDE, MAX_PLANT_ROWS, Plant,
    Terrain,
};
use reflect::command::{Commands, Effect, Nothing};
use reflect::reflect;
use reflect::value::Value;

use super::fields::{read, write};
use super::{Desk, LayerParts, Paths, PlantParts, With, command, in_project, shown, table, world};
use crate::level_edit::{Brush, Falloff, LevelEditor, ShapeRule, Tool as Stroke};

const WIDEST: f64 = (MAX_LAND_TILES * TILE) as f64;
/// Side of new ground in metres, unless the level is larger.
const SIDE: f32 = 200.0;
const FINEST: f64 = MAX_HEIGHTFIELD_SIDE as f64;

reflect! {
    #[reflect(version = 1)]
    pub struct Create {
        #[reflect(unit = "m", min = 1.0, max = WIDEST, help = "Without it, as wide as the level.")]
        size: Option<f64>,
        #[reflect(default = false, help = "It gets a file of its own next to the level, one point \
                                           for each metre, and it can have holes. Its size is the \
                                           next multiple of 128 m.")]
        large: bool
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Size {
        #[reflect(unit = "m", help = "Along each side, around the middle of the level.")]
        size: f64
    }
}

reflect! {
    pub enum Tool {
        Raise, Lower, Smooth, Flatten, Roughen, Rain, Slide, Paint, Blend, Hole, FillHole,
        ClearPlants, GrowPlants
    }
}

reflect! {
    pub enum Edge { Smooth, Straight, Dome, Peak }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Shape {
        tool: Tool,
        #[reflect(unit = "m", help = "Places on the ground, x and z, that the brush goes through.")]
        through: Vec<[f64; 2]>,
        #[reflect(unit = "m", default = 6.0, min = 0.01, max = WIDEST)]
        radius: f64,
        #[reflect(default = 0.0, min = 0.0, max = 1.0, help = "The part of the radius with the full effect.")]
        hardness: f64,
        #[reflect(default = Edge::Smooth)]
        edge: Edge,
        #[reflect(default = 4.0, min = 0.0, help = "In a second: metres for `raise`, `lower` and \
                                                    `roughen`, otherwise how fast it works.")]
        strength: f64,
        #[reflect(unit = "s", default = 1.0, min = 0.001, max = 3600.0, help = "How long the \
                                                    brush takes for all of it.")]
        seconds: f64,
        #[reflect(unit = "m", help = "For `flatten`. Without it, the height where it begins.")]
        height: Option<f64>,
        #[reflect(unit = "m", default = 6.0, min = 0.01, help = "Width of the bumps for `roughen`.")]
        bump: f64,
        #[reflect(unit = "degrees", default = 35.0, min = 0.0, max = 88.0, help = "The steepest \
                                                    that stays, for `slide`.")]
        steepest: f64,
        #[reflect(help = "The name of the layer, for `paint`.")]
        layer: Option<String>,
        #[reflect(default = 1.0, min = 0.0, max = 1.0, help = "The share that the layer goes to, \
                                                    for `paint`.")]
        amount: f64,
        #[reflect(help = "The name of the only plants that are meant, for `clear_plants` and \
                          `grow_plants`.")]
        plant: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Ramp {
        #[reflect(unit = "m")]
        from: [f64; 3],
        #[reflect(unit = "m")]
        to: [f64; 3],
        #[reflect(unit = "m", default = 4.0, min = 0.01)]
        width: f64,
        #[reflect(unit = "m", default = 2.0, min = 0.0, help = "Where it goes over into the ground, \
                                                    on each side.")]
        blend: f64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Places {
        #[reflect(unit = "m", help = "Places, x and z.")]
        at: Vec<[f64; 2]>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Heights {
        #[reflect(unit = "m", help = "One for each place. Roads have shaped the ground.")]
        heights: Vec<f64>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Named {
        name: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct NewName {
        #[reflect(help = "Without it, one that is free.")]
        name: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct OfLayer {
        #[reflect(help = "The name of the layer.")]
        layer: String,
        #[reflect(help = "Another name for it.")]
        name: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct OfPlant {
        #[reflect(help = "The name of the plants.")]
        plant: String,
        #[reflect(help = "Another name for them.")]
        name: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct PaintByShape {
        #[reflect(help = "The name of the layer.")]
        layer: String,
        #[reflect(unit = "degrees", min = 0.0, max = 90.0, help = "How steep the ground is, from \
                                                    and to.")]
        slope: Option<[f64; 2]>,
        #[reflect(unit = "degrees", default = 6.0, min = 0.0, max = 90.0, help = "Where it goes \
                                                    over into the other layers.")]
        slope_fade: f64,
        #[reflect(unit = "m", help = "How high the ground is, from and to.")]
        height: Option<[f64; 2]>,
        #[reflect(unit = "m", default = 2.0, min = 0.0, help = "Where it goes over into the other \
                                                    layers.")]
        height_fade: f64,
        #[reflect(unit = "m", default = 0.0, min = 0.0, help = "How far the heights go up and down \
                                                    from place to place.")]
        wobble: f64,
        #[reflect(default = 1.0, min = 0.0, max = 1.0, help = "The share that the layer goes to.")]
        amount: f64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Resample {
        #[reflect(min = 2.0, max = FINEST, help = "Points for the heights along each side.")]
        points: Option<u64>,
        #[reflect(min = 2.0, max = FINEST, help = "Points for the layers along each side.")]
        paint_points: Option<u64>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct FromPicture {
        #[reflect(help = "A picture in the project, with shades of gray for heights.")]
        path: String,
        #[reflect(unit = "m", default = -256.0, min = -16000.0, max = 16000.0)]
        black: f64,
        #[reflect(unit = "m", default = 256.0, min = -16000.0, max = 16000.0)]
        white: f64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Ground {
        #[reflect(unit = "m", help = "Along each side, around the middle of the level.")]
        size: f64,
        #[reflect(help = "It has a file of its own next to the level.")]
        large: bool,
        layers: Vec<With<Named, LayerParts>>,
        plants: Vec<With<Named, PlantParts>>
    }
}

fn ground(editor: &LevelEditor) -> Result<&Terrain, String> {
    let ground = editor.level().terrain.as_ref();
    ground.ok_or_else(|| "the level has no ground".to_owned())
}

fn has_ground<D: Desk>(desk: &D) -> Result<(), String> {
    ground(&desk.session().editor).map(|_| ())
}

/// The place of a name in a list, or all names that there are.
fn find<'a>(
    what: &str,
    name: &str,
    all: impl Iterator<Item = &'a String>,
) -> Result<usize, String> {
    let all: Vec<&str> = all.map(String::as_str).collect();
    let found = all.iter().position(|other| *other == name);
    found.ok_or_else(|| match &all[..] {
        [] => format!("the ground has no {what}s yet"),
        all => format!("the ground has no {what} `{name}`, only {}", all.join(", ")),
    })
}

fn layer_of(editor: &LevelEditor, name: &str) -> Result<usize, String> {
    let layers = ground(editor)?.layers.iter();
    find("layer", name, layers.map(|layer| &layer.name))
}

fn plant_of(editor: &LevelEditor, name: &str) -> Result<usize, String> {
    let plants = ground(editor)?.plants.iter();
    find("plant", name, plants.map(|plant| &plant.name))
}

/// `Layer1`, `Layer2` or the first one that is free.
fn free_name<'a>(word: &str, all: impl Iterator<Item = &'a String> + Clone) -> String {
    let names = (all.clone().count() + 1..).map(|n| format!("{word}{n}"));
    let mut free = names.filter(|name| !all.clone().any(|other| other == name));
    free.next().unwrap_or_default()
}

/// The new name of something, if no other has it.
fn new_name<'a>(
    name: &str,
    mut others: impl Iterator<Item = &'a String>,
) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("a name cannot be empty".to_owned());
    }
    if others.any(|other| other == name) {
        return Err(format!("there is a `{name}` already"));
    }
    Ok(name.to_owned())
}

fn create<D: Desk>(desk: &mut D, new: Create) -> Result<Size, String> {
    let session = desk.session_mut();
    let [x, _, z] = session.editor.level().world.size;
    let size = new.size.map_or(x.max(z).max(SIDE), |size| size as f32);
    if new.large {
        let tiles = (f64::from(size) / TILE as f64).ceil() as usize;
        session
            .create_land(tiles.clamp(1, MAX_LAND_TILES))
            .map_err(shown)?;
    } else {
        let done = session.editor.edit("Create Ground", |tx| {
            *tx.terrain() = Some(Terrain::flat(size));
            Ok(())
        });
        done.map_err(shown)?;
    }
    let size = ground(&session.editor)?.size.into();
    Ok(Size { size })
}

fn shape<D: Desk>(desk: &mut D, what: Shape) -> Result<Nothing, String> {
    let editor = &mut desk.session_mut().editor;
    let rate = what.strength;
    let plant = match &what.plant {
        Some(name) => Some(plant_of(editor, name)?),
        None => None,
    };
    let tool = match what.tool {
        Tool::Raise => Stroke::Raise { rate },
        Tool::Lower => Stroke::Raise { rate: -rate },
        Tool::Smooth => Stroke::Smooth { rate },
        Tool::Flatten => Stroke::Flatten {
            rate,
            height: what.height,
        },
        Tool::Roughen => Stroke::Noise {
            rate,
            size: what.bump,
        },
        Tool::Rain => Stroke::Rain { rate },
        Tool::Slide => Stroke::Slide {
            rate,
            angle: what.steepest.to_radians(),
        },
        Tool::Paint => {
            let layer = what.layer.ok_or("`paint` needs the name of a `layer`")?;
            Stroke::Paint {
                layer: layer_of(editor, &layer)?,
                rate,
                amount: what.amount,
            }
        }
        Tool::Blend => Stroke::Blend { rate },
        Tool::Hole => Stroke::Hole { open: true },
        Tool::FillHole => Stroke::Hole { open: false },
        Tool::ClearPlants => Stroke::Clear { plant, grow: false },
        Tool::GrowPlants => Stroke::Clear { plant, grow: true },
    };
    let brush = Brush {
        radius: what.radius,
        hardness: what.hardness,
        falloff: match what.edge {
            Edge::Smooth => Falloff::Smooth,
            Edge::Straight => Falloff::Linear,
            Edge::Dome => Falloff::Dome,
            Edge::Peak => Falloff::Peak,
        },
    };
    let Some(&first) = what.through.first() else {
        return Err("`through` names no place".to_owned());
    };
    // The brush is as fast everywhere, and rests for its own radius at the beginning.
    let mut last = first;
    let mut ways = Vec::with_capacity(what.through.len());
    for &at in &what.through {
        ways.push((at[0] - last[0]).hypot(at[1] - last[1]));
        last = at;
    }
    ways[0] = what.radius;
    let all: f64 = ways.iter().sum();
    editor.begin_stroke(brush, tool).map_err(shown)?;
    for (at, way) in what.through.iter().zip(ways) {
        // Twice at the same place needs no time.
        if way > 0.0 {
            editor.stroke_to(*at, what.seconds * way / all);
        }
    }
    editor.finish_stroke().map_err(shown)?;
    Ok(Nothing {})
}

/// Plants with other values as what they are now, a model or blades of grass, suits them.
fn become_of(plant: &Plant, model: Option<String>) -> Plant {
    if plant.model.is_some() == model.is_some() {
        return Plant {
            model,
            ..plant.clone()
        };
    }
    let new = match model {
        Some(model) => Plant::of(plant.name.as_str(), model),
        None => Plant::blades(plant.name.as_str()),
    };
    Plant {
        on: plant.on.clone(),
        heights: plant.heights,
        groups: plant.groups,
        gaps: plant.gaps,
        ..new
    }
}

/// Changes plants. What is not named follows from the rest where it has to.
fn grow<D: Desk>(desk: &mut D, plant: &mut Plant, change: Value) -> Result<(), String> {
    let mut next = plant.clone();
    write(&mut next, change.clone(), &mut table(desk), world::plant)?;
    if next.model.is_some() != plant.model.is_some() {
        next = become_of(plant, next.model);
        write(&mut next, change, &mut table(desk), world::plant)?;
    }
    let least = match next.solid {
        Some(_) => LEAST_SOLID_SPACING,
        None => LEAST_SPACING,
    };
    next.every = next.every.max(least);
    next.reach = next.reach.min(next.every * MAX_PLANT_ROWS);
    *plant = next;
    Ok(())
}

fn add_layer<D: Desk>(desk: &mut D, new: With<NewName, LayerParts>) -> Result<Named, String> {
    let layers = ground(&desk.session().editor)?
        .layers
        .iter()
        .map(|layer| &layer.name);
    let name = match new.head.name {
        Some(name) => new_name(&name, layers)?,
        None => free_name("Layer", layers),
    };
    let mut layer = GroundLayer::new(name.clone());
    write(&mut layer, new.change, &mut table(desk), world::layer)?;
    let editor = &mut desk.session_mut().editor;
    editor.add_ground_layer(layer).map_err(shown)?;
    Ok(Named { name })
}

fn change_layer<D: Desk>(desk: &mut D, new: With<OfLayer, LayerParts>) -> Result<Named, String> {
    let index = layer_of(&desk.session().editor, &new.head.layer)?;
    let mut layer = ground(&desk.session().editor)?.layers[index].clone();
    write(&mut layer, new.change, &mut table(desk), world::layer)?;
    let mut name = layer.name.clone();
    let editor = &mut desk.session_mut().editor;
    editor.set_ground_layer(index, layer).map_err(shown)?;
    if let Some(new) = new.head.name.filter(|new| new.trim() != name) {
        name = new_name(&new, ground(editor)?.layers.iter().map(|layer| &layer.name))?;
        let done = editor.edit("Rename Layer", |tx| {
            if let Some(ground) = tx.terrain() {
                ground.rename_layer(index, &name);
            }
            Ok(())
        });
        done.map_err(shown)?;
    }
    Ok(Named { name })
}

fn add_plant<D: Desk>(desk: &mut D, new: With<NewName, PlantParts>) -> Result<Named, String> {
    let plants = ground(&desk.session().editor)?
        .plants
        .iter()
        .map(|plant| &plant.name);
    let name = match new.head.name {
        Some(name) => new_name(&name, plants)?,
        None => free_name("Plant", plants),
    };
    let mut plant = Plant::blades(name.clone());
    grow(desk, &mut plant, new.change)?;
    let editor = &mut desk.session_mut().editor;
    editor.add_plant(plant).map_err(shown)?;
    Ok(Named { name })
}

fn change_plant<D: Desk>(desk: &mut D, new: With<OfPlant, PlantParts>) -> Result<Named, String> {
    let index = plant_of(&desk.session().editor, &new.head.plant)?;
    let mut plant = ground(&desk.session().editor)?.plants[index].clone();
    grow(desk, &mut plant, new.change)?;
    let mut name = plant.name.clone();
    let editor = &mut desk.session_mut().editor;
    if let Some(new) = new.head.name.filter(|new| new.trim() != name) {
        name = new_name(&new, ground(editor)?.plants.iter().map(|plant| &plant.name))?;
    }
    let done = editor.edit("Change Plants", |tx| {
        if let Some(ground) = tx.terrain() {
            ground.plants[index] = plant;
            ground.rename_plant(index, &name);
        }
        Ok(())
    });
    done.map_err(shown)?;
    Ok(Named { name })
}

fn paint_by_shape<D: Desk>(desk: &mut D, what: PaintByShape) -> Result<Nothing, String> {
    let editor = &mut desk.session_mut().editor;
    let layer = layer_of(editor, &what.layer)?;
    let usual = ShapeRule::default();
    let rule = ShapeRule {
        slope: what.slope.map_or(usual.slope, |[from, to]| {
            // Nothing is steeper than straight up.
            let to = if to >= 90.0 {
                FRAC_PI_2
            } else {
                to.to_radians()
            };
            [from.to_radians(), to]
        }),
        slope_fade: what.slope_fade.to_radians(),
        height: what.height.unwrap_or(usual.height),
        height_fade: what.height_fade,
        wobble: what.wobble,
        amount: what.amount,
    };
    editor.paint_by_shape(layer, &rule).map_err(shown)?;
    Ok(Nothing {})
}

fn from_picture<D: Desk>(desk: &mut D, what: FromPicture) -> Result<Size, String> {
    let session = desk.session_mut();
    let picture = in_project(session, &what.path)?;
    let range = [what.black, what.white].map(|metres| metres as f32);
    let new = session.heights_from(&picture, range).run()?;
    session.take_heights(new).map_err(shown)?;
    let size = ground(&session.editor)?.size.into();
    Ok(Size { size })
}

fn look<D: Desk>(desk: &mut D, _: Nothing) -> Result<Ground, String> {
    let level = desk.session().editor.level();
    let ground = ground(&desk.session().editor)?;
    let files = Paths(level);
    let layers = ground.layers.iter().map(|layer| {
        let name = layer.name.clone();
        With::new(Named { name }, read(layer, &files, world::layer))
    });
    let plants = ground.plants.iter().map(|plant| {
        let name = plant.name.clone();
        With::new(Named { name }, read(plant, &files, world::plant))
    });
    Ok(Ground {
        size: ground.size.into(),
        large: ground.file.is_some(),
        layers: layers.collect(),
        plants: plants.collect(),
    })
}

pub(super) fn add<D: Desk + 'static>(all: &mut Commands<D>) {
    use Effect::{Changes, Looks};
    let help = "Gives the level flat ground.";
    let new = command(("ground.create", "Create Ground", help), Changes, create);
    all.add(new.when(|desk: &D| match has_ground(desk) {
        Ok(()) => Err("the level has ground already".to_owned()),
        Err(_) => Ok(()),
    }));
    // The rest needs ground.
    let mut with = |command: reflect::command::Command<D>| all.add(command.when(has_ground));
    let help = "Leads a brush over the ground.";
    with(command(
        ("ground.shape", "Shape Ground", help),
        Changes,
        shape,
    ));
    let ramp = |desk: &mut D, what: Ramp| {
        let [from, to] = [what.from, what.to].map(DVec3::from_array);
        let editor = &mut desk.session_mut().editor;
        editor
            .ramp(from, to, what.width, what.blend)
            .map_err(shown)?;
        Ok(Nothing {})
    };
    let help = "Lays a straight slope from one place to another.";
    with(command(("ground.ramp", "Lay Ramp", help), Changes, ramp));
    let heights = |desk: &mut D, what: Places| {
        let there = desk.session().editor.ground_at(what.at);
        let heights = there.into_iter().map(|at| at.y).collect();
        Ok(Heights { heights })
    };
    let help = "Says how high the ground is at places.";
    with(command(
        ("ground.height", "Measure Ground", help),
        Looks,
        heights,
    ));
    let help = "Says how large the ground is, what it is made of and what grows on it.";
    with(command(("ground.read", "Read Ground", help), Looks, look));
    let help = "Adds a material above the others. The first one covers everything, and later ones \
                are nowhere until they are painted.";
    with(command(
        ("ground.add_layer", "Add Ground Layer", help),
        Changes,
        add_layer,
    ));
    let help = "Changes a material of the ground. Where it is painted stays.";
    with(command(
        ("ground.change_layer", "Change Ground Layer", help),
        Changes,
        change_layer,
    ));
    let remove = |desk: &mut D, what: Named| {
        let editor = &mut desk.session_mut().editor;
        let index = layer_of(editor, &what.name)?;
        editor.remove_ground_layer(index).map_err(shown)?;
        Ok(what)
    };
    let help = "Removes a material. The others fill its place, and what grew only there goes too.";
    with(command(
        ("ground.remove_layer", "Remove Ground Layer", help),
        Changes,
        remove,
    ));
    let help = "Paints a layer wherever the ground is so steep or so high.";
    with(command(
        ("ground.paint_by_shape", "Paint by Shape", help),
        Changes,
        paint_by_shape,
    ));
    let resample = |desk: &mut D, what: Resample| {
        let editor = &mut desk.session_mut().editor;
        if let Some(points) = what.points {
            editor.resample_terrain(points as usize).map_err(shown)?;
        }
        if let Some(points) = what.paint_points {
            editor.resample_mix(points as usize).map_err(shown)?;
        }
        Ok(Nothing {})
    };
    let help = "Changes how finely the shape and the layers of small ground are kept.";
    with(command(
        ("ground.resample", "Resample Ground", help),
        Changes,
        resample,
    ));
    let help = "Lets something grow on the ground, grass if it has no model.";
    with(command(
        ("plant.add", "Add Plants", help),
        Changes,
        add_plant,
    ));
    let help = "Changes what grows on the ground.";
    with(command(
        ("plant.change", "Change Plants", help),
        Changes,
        change_plant,
    ));
    let remove = |desk: &mut D, what: Named| {
        let editor = &mut desk.session_mut().editor;
        let index = plant_of(editor, &what.name)?;
        editor.remove_plant(index).map_err(shown)?;
        Ok(what)
    };
    let help = "Lets something grow no more.";
    with(command(
        ("plant.remove", "Remove Plants", help),
        Changes,
        remove,
    ));
    let help = "Shapes the ground after a picture. A level without ground gets one metre for each \
                point.";
    let new = ("ground.from_picture", "Heights from Picture", help);
    all.add(command(new, Changes, from_picture));
}
