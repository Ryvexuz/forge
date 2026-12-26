//! The properties of the chosen parts, of a look or of the whole screen.

use std::collections::BTreeMap;
use std::sync::Arc;

use asset_db::catalog::{relative_uri, resolve_uri};
use game_ui::{Align, Color, Ease, Fill, Justify, Node, Part, PartDef, PieceDef, Prop, ScreenDef};
use game_ui::{LookDef, Shadow, State, TextAlign, Value, Values};
use live_link::level_document::AssetKind;
use studio_ui::controls::button::Button;
use studio_ui::controls::choice::choice;
use studio_ui::controls::color::{ColorSpec, to_linear, to_srgb};
use studio_ui::controls::number::{NumberField, NumberSpec};
use studio_ui::controls::property::{AssetSpec, PropertyGrid, Rows};
use studio_ui::units::Unit;
use studio_ui::{Edit, Icon, Palette, RichText, ScrollArea, Ui, theme};
use words::{Book, Message, Reader};

use crate::document::Document;
use crate::parts::{get, get_mut, kind_name, title};
use crate::{Chosen, free_look, rename_look, trial};

/// What rows need to show and change values.
pub struct Work<'a> {
    pub document: &'a mut Document,
    pub chosen: &'a mut Chosen,
    /// `hover` and the like, or nothing for how it looks usually.
    pub state: &'a mut String,
    /// Paths of the textures and fonts in the project.
    pub pictures: &'a [String],
    pub fonts: &'a [String],
    /// The texts of the game in all its languages.
    pub words: &'a Arc<Book>,
    /// Where the first chosen part is in its parent, and how large the parent
    /// is, in units.
    pub place: Option<([f32; 4], [f32; 2])>,
}

/// How a property shows.
#[derive(Clone, Copy)]
enum Show {
    /// Units, a share of the parent, or neither.
    Length,
    Number(fn() -> NumberSpec),
    /// Four numbers, with the letters of what they are.
    Four([&'static str; 4]),
    Two,
    Color,
    Fill,
    Words(&'static [&'static str]),
    Flag,
    Shadow,
    Font,
}

const SIDES: Show = Show::Four(["L", "T", "R", "B"]);
const CORNERS: Show = Show::Four(["↖", "↗", "↘", "↙"]);

fn units() -> NumberSpec {
    NumberSpec::default()
        .range(0.0, 1e5)
        .decimals(0, 1)
        .speed(1.0)
}

fn any_units() -> NumberSpec {
    units().range(-1e5, 1e5)
}

fn factor() -> NumberSpec {
    NumberSpec::default().range(0.0, 100.0).decimals(0, 3)
}

fn share() -> NumberSpec {
    NumberSpec::percent().range(0.0, 1.0)
}

fn percent() -> NumberSpec {
    NumberSpec::percent().range(0.0, 100.0)
}

fn seconds() -> NumberSpec {
    factor().unit(Unit::TIME)
}

fn degrees() -> NumberSpec {
    let spec = NumberSpec::default().unit(Unit::DEGREES);
    spec.range(-3600.0, 3600.0).decimals(0, 1).speed(0.5)
}

fn text_size() -> NumberSpec {
    units().range(1.0, 1000.0)
}

fn weight() -> NumberSpec {
    NumberSpec::whole().range(100.0, 900.0).speed(5.0)
}

struct Row {
    name: &'static str,
    label: &'static str,
    show: Show,
}

const fn row(name: &'static str, label: &'static str, show: Show) -> Row {
    Row { name, label, show }
}

const PLACE: &[Row] = &[
    row("left", "Left", Show::Length),
    row("top", "Top", Show::Length),
    row("right", "Right", Show::Length),
    row("bottom", "Bottom", Show::Length),
];

const SIZE: &[Row] = &[
    row("width", "Width", Show::Length),
    row("height", "Height", Show::Length),
    row("min_width", "Least width", Show::Length),
    row("min_height", "Least height", Show::Length),
    row("max_width", "Most width", Show::Length),
    row("max_height", "Most height", Show::Length),
    row("aspect", "Proportion", Show::Number(factor)),
    row("grow", "Grows", Show::Number(factor)),
    row("shrink", "Shrinks", Show::Number(factor)),
    row("align_self", "Lies across", Show::Words(Align::WORDS)),
    row("margin", "Room around", SIDES),
];

const INSIDE: &[Row] = &[
    row("padding", "Room inside", SIDES),
    row("gap", "Between parts", Show::Two),
    row("justify", "Along", Show::Words(Justify::WORDS)),
    row("align", "Across", Show::Words(Align::WORDS)),
    row("wrap", "New line if full", Show::Flag),
    row("clip", "Cuts off", Show::Flag),
];

const SURFACE: &[Row] = &[
    row("background", "Background", Show::Fill),
    row("radius", "Corners", CORNERS),
    row("border", "Border", Show::Number(units)),
    row("border_color", "Border color", Show::Color),
    row("shadow", "Shadow", Show::Shadow),
    row("accent", "Accent", Show::Color),
];

const WORDS: &[Row] = &[
    row("color", "Text color", Show::Color),
    row("text_size", "Text size", Show::Number(text_size)),
    row("weight", "Weight", Show::Number(weight)),
    row("italic", "Italic", Show::Flag),
    row("font", "Font", Show::Font),
    row("text_align", "Text goes", Show::Words(TextAlign::WORDS)),
    row("text_wrap", "New lines", Show::Flag),
    row("outline", "Outline", Show::Number(units)),
    row("outline_color", "Outline color", Show::Color),
    row("text_shadow", "Text shadow", Show::Shadow),
];

const MOTION: &[Row] = &[
    row("opacity", "Opacity", Show::Number(share)),
    row("offset", "Moved", Show::Two),
    row("scale", "Sized", Show::Number(percent)),
    row("rotate", "Turned", Show::Number(degrees)),
    row("transition", "Changes take", Show::Number(seconds)),
    row("ease", "Changes run", Show::Words(Ease::WORDS)),
];

const OTHERS: &[Row] = &[
    row("through", "Clicks go through", Show::Flag),
    row("mirror", "Turns with language", Show::Flag),
];

/// The states in the order that people think of them.
const STATES: [(&str, &str); 8] = [
    ("", "Usual"),
    ("hover", "Hover"),
    ("focused", "Focused"),
    ("pressed", "Pressed"),
    ("checked", "On"),
    ("disabled_style", "Disabled"),
    ("enter", "Comes"),
    ("leave", "Goes"),
];

/// What a property is if nobody says anything. `None` for those that then do
/// not count at all.
fn plain(name: &str) -> Option<Value> {
    Some(match name {
        "left" | "top" | "right" | "bottom" | "align_self" | "aspect" => return None,
        "width" | "height" | "min_width" | "min_height" | "max_width" | "max_height" => {
            "auto".into()
        }
        "shrink" | "opacity" | "scale" => 1.0.into(),
        "margin" | "padding" | "radius" => [0.0; 4].into(),
        "gap" | "offset" => [0.0; 2].into(),
        "align" => "stretch".into(),
        "justify" | "text_align" => "start".into(),
        "wrap" | "clip" | "italic" | "through" => false.into(),
        "text_wrap" | "mirror" => true.into(),
        "background" => "#0000".into(),
        "border_color" | "accent" | "color" => "#fff".into(),
        "outline_color" => "#000".into(),
        "shadow" | "text_shadow" => {
            Value::List(vec!["#0000".into(), 0.0.into(), 0.0.into(), 0.0.into()])
        }
        "ease" => "out".into(),
        "text_size" => 28.0.into(),
        "weight" => 400.0.into(),
        "font" => "".into(),
        // Those that only one kind has.
        "fit" => "contain".into(),
        "part" => [0.0, 0.0, 1.0, 1.0].into(),
        "slices" => [0.0; 4].into(),
        "columns" => 2.0.into(),
        "max" => 1.0.into(),
        "limit" => 200.0.into(),
        "across" | "on" | "secret" | "disabled" | "focus" => false.into(),
        "text" | "hint" | "picture" => "".into(),
        _ => 0.0.into(),
    })
}

/// What this kind of part has from the start, usually or in a state.
fn built_in(part: Part, state: &str, name: &str) -> Option<Value> {
    let node = Node::make(part, &Values::new()).ok()?;
    let state = State::ALL.iter().find(|(known, _)| *known == state);
    let props = match state {
        None => node.props,
        Some((_, state)) => {
            let states = node.states.into_iter().filter(|(s, _)| s == state);
            states.flat_map(|(_, props)| props).collect()
        }
    };
    let found = props
        .iter()
        .rev()
        .filter_map(Prop::write)
        .find(|(known, _)| *known == name);
    found.map(|(_, value)| value)
}

fn same(name: &str, a: &Value, b: &Value) -> bool {
    let read = |value| Prop::parse(name, value).and_then(Result::ok);
    a == b || read(a).is_some_and(|a| Some(a) == read(b))
}

/// What a value would be without the part's own word on it.
fn usual(screen: &ScreenDef, part: &PartDef, state: &str, name: &str) -> Option<Value> {
    let look = screen.looks.get(&part.look);
    if state.is_empty() {
        let shared = look.and_then(|look| look.values.get(name).cloned());
        return shared
            .or_else(|| built_in(part.part, "", name))
            .or_else(|| plain(name));
    }
    let shared = look.and_then(|look| look.states.get(state)?.get(name).cloned());
    let own = || part.values.get(name).cloned();
    // A background of its own holds in the built-in states, too.
    let colored = name == "background" && (own().is_some() || shared.is_some());
    let built = || built_in(part.part, state, name).filter(|_| !colored);
    shared
        .or_else(built)
        .or_else(own)
        .or_else(|| usual(screen, part, "", name))
}

/// The same for a look, which stands on nothing.
fn usual_in_look(look: &LookDef, state: &str, name: &str) -> Option<Value> {
    let own = || look.values.get(name).cloned().filter(|_| !state.is_empty());
    own().or_else(|| plain(name))
}

/// What the rows are about.
#[derive(Clone)]
enum Of {
    Parts(Vec<u32>),
    Look(String),
}

fn group<'a>(
    values: &'a mut Values,
    states: &'a mut BTreeMap<String, Values>,
    state: &str,
) -> &'a mut Values {
    match state {
        "" => values,
        state => states.entry(state.to_owned()).or_default(),
    }
}

/// Sets a value of everything chosen. One that says the usual is left out.
fn set(screen: &mut ScreenDef, of: &Of, state: &str, name: &str, value: Option<&Value>) {
    let keep = |usual: Option<Value>| {
        value
            .filter(|value| !usual.is_some_and(|usual| same(name, &usual, value)))
            .cloned()
    };
    let put = |values: &mut Values, value: Option<Value>| match value {
        Some(value) => {
            values.insert(name.to_owned(), value);
        }
        None => {
            values.remove(name);
        }
    };
    match of {
        Of::Look(look) => {
            let Some(look) = screen.looks.get_mut(look) else {
                return;
            };
            let value = keep(usual_in_look(look, state, name));
            put(group(&mut look.values, &mut look.states, state), value);
            look.states.retain(|_, values| !values.is_empty());
        }
        Of::Parts(ids) => {
            for id in ids {
                let value = match get(screen, *id) {
                    Some(part) => keep(usual(screen, part, state, name)),
                    None => continue,
                };
                if let Some(part) = get_mut(screen, *id) {
                    put(group(&mut part.values, &mut part.states, state), value);
                    part.states.retain(|_, values| !values.is_empty());
                }
            }
        }
    }
}

/// Changes what a label says and keeps how it looks.
pub fn set_text(part: &mut PartDef, text: &str) {
    match part.text.first_mut() {
        Some(piece) => text.clone_into(&mut piece.text),
        None => part.text = PartDef::label(text).text,
    }
}

fn number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(v)) => f64::from(*v),
        _ => 0.0,
    }
}

fn numbers<const N: usize>(value: Option<&Value>) -> [f64; N] {
    let list: Vec<f64> = match value {
        Some(Value::List(list)) => list.iter().map(|v| number(Some(v))).collect(),
        value => vec![number(value)],
    };
    // One is for all, and two are for the sides and for top and bottom.
    std::array::from_fn(|i| list.get(i % list.len().max(1)).copied().unwrap_or(0.0))
}

/// The shortest way to write numbers for four sides or two directions.
fn short<const N: usize>(numbers: [f64; N]) -> Value {
    let numbers = numbers.map(|v| v as f32);
    if numbers.iter().all(|v| *v == numbers[0]) {
        return Value::Number(numbers[0]);
    }
    if let [a, b, c, d] = numbers[..]
        && (a, b) == (c, d)
    {
        return [a, b].into();
    }
    numbers.into()
}

/// A colour as the picker wants it.
fn linear(color: Color) -> [f32; 4] {
    let [r, g, b, a] = color;
    let [r, g, b] = [r, g, b].map(to_linear);
    [r, g, b, a]
}

fn as_written(color: [f32; 4]) -> Value {
    let [r, g, b, a] = color;
    let [r, g, b] = [r, g, b].map(to_srgb);
    let written = Prop::Color([r, g, b, a]).write();
    written.map_or_else(|| "#fff".into(), |(_, value)| value)
}

fn fill_of(value: Option<&Value>) -> Fill {
    match value.and_then(|value| Prop::parse("background", value)) {
        Some(Ok(Prop::Background(fill))) => fill,
        _ => Fill::plain([0.0; 4]),
    }
}

fn shadow_of(value: Option<&Value>) -> Shadow {
    match value.and_then(|value| Prop::parse("shadow", value)) {
        Some(Ok(Prop::Shadow(shadow))) => shadow,
        _ => Shadow {
            color: [0.0; 4],
            offset: [0.0; 2],
            blur: 0.0,
        },
    }
}

const COLOR: ColorSpec = ColorSpec {
    alpha: true,
    hdr: false,
};

/// A word in the way it is shown: `space between` for `between`.
fn shown(word: &str) -> &str {
    match word {
        "stretch" => "Stretch",
        "start" => "Start",
        "center" => "Center",
        "end" => "End",
        "baseline" => "Baseline",
        "between" => "Space Between",
        "around" => "Space Around",
        "evenly" => "Space Evenly",
        "linear" => "Even",
        "in" => "Slow Start",
        "out" => "Slow End",
        "in_out" => "Slow Start and End",
        "back" => "Over the End",
        "bounce" => "Bounce",
        word => word,
    }
}

pub fn show(ui: &mut Ui, work: &mut Work<'_>) {
    ScrollArea::vertical()
        .id_salt("menu inspector")
        .auto_shrink([false, false])
        .show(ui, |ui| match work.chosen.clone() {
            Chosen::Screen => screen(ui, work),
            Chosen::Look(name) => look(ui, work, &name),
            Chosen::Parts(ids) => part(ui, work, ids),
        });
}

fn screen(ui: &mut Ui, work: &mut Work<'_>) {
    let now = work.document.now();
    let (layer, modal) = (now.layer, now.modal);
    PropertyGrid::new("Screen").show(ui, |rows| {
        rows.section("Screen", |rows| {
            let spec = NumberSpec::whole().range(-1e5, 1e5).speed(0.1);
            work.document.number(
                rows,
                "Layer",
                spec,
                Some(0.0),
                layer.into(),
                |screen, to| {
                    screen.layer = to as i32;
                },
            );
            work.document
                .toggle(rows, "Takes all input", modal, |screen, to| {
                    screen.modal = to;
                });
        });
    });
    note(
        ui,
        "Screens on a higher layer are in front. One that takes all input is a menu: the game waits.",
    );
}

fn note(ui: &mut Ui, text: &str) {
    ui.add_space(theme::space::S);
    let weak = Palette::of(ui).text_weak;
    ui.label(RichText::new(text).color(weak));
}

fn look(ui: &mut Ui, work: &mut Work<'_>, name: &str) {
    let Some(now) = work.document.now().looks.get(name).cloned() else {
        return;
    };
    let mut renamed = None;
    PropertyGrid::new("Look Name").show(ui, |rows| {
        work.document.whole_text(rows, "Look", name, |screen, to| {
            let to = to.trim();
            rename_look(screen, name, to)?;
            renamed = Some(to.to_owned());
            Ok(())
        });
    });
    states(ui, work.state, &now.states);
    let state = work.state.clone();
    PropertyGrid::new("Look").show(ui, |rows| {
        let mut group = Group {
            of: Of::Look(name.to_owned()),
            state: &state,
            work,
            part: None,
            look: Some(&now),
        };
        for (title, list) in [
            ("Surface", SURFACE),
            ("Words", WORDS),
            ("Picture", MOTION),
            ("Size", SIZE),
            ("Inside", INSIDE),
        ] {
            rows.section(title, |rows| group.rows(rows, list));
        }
    });
    if let Some(name) = renamed {
        *work.chosen = Chosen::Look(name);
    }
}

/// Which state the rows are about. A dot marks those that change something.
fn states(ui: &mut Ui, state: &mut String, now: &BTreeMap<String, Values>) {
    ui.add_space(theme::space::S);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = studio_ui::vec2(2.0, 2.0);
        for (name, title) in STATES {
            let title = match now.contains_key(name) {
                true => format!("{title} •"),
                false => title.to_owned(),
            };
            let button = Button::new(&title).selected(state == name);
            if ui.add(button).clicked() {
                name.clone_into(state);
            }
        }
    });
    ui.add_space(theme::space::S);
}

fn part(ui: &mut Ui, work: &mut Work<'_>, ids: Vec<u32>) {
    let first = ids
        .first()
        .and_then(|id| get(work.document.now(), *id))
        .cloned();
    let Some(now) = first else {
        return;
    };
    if ids.len() > 1 {
        let text = format!("{} parts. Changes go to all of them.", ids.len());
        note(ui, &text);
    }
    let is_root = now.id == work.document.now().root.id;
    let of = Of::Parts(ids.clone());
    PropertyGrid::new("Part").show(ui, |rows| {
        rows.section(kind_name(now.part), |rows| {
            if ids.len() == 1 {
                named(rows, work, &now);
            }
            let looks: Vec<String> = work.document.now().looks.keys().cloned().collect();
            let look = Some(&*now.look).filter(|look| !look.is_empty());
            work.document
                .named(rows, "Look", &looks, Some("None"), look, |screen, to| {
                    let to = to.unwrap_or_default();
                    for id in &ids {
                        if let Some(part) = get_mut(screen, *id) {
                            part.look.clone_from(&to);
                        }
                    }
                });
            let mut group = Group {
                of: of.clone(),
                state: "",
                work,
                part: Some(&now),
                look: None,
            };
            content(rows, &mut group, &now);
        });
    });
    if !now.values.is_empty() || !now.states.is_empty() {
        let button = Button::new("Make a Look of This").icon(Icon::Material);
        if ui.add(button).clicked() {
            make_look(work, &now);
        }
    }
    states(ui, work.state, &now.states);
    let state = work.state.clone();
    PropertyGrid::new("Part Look").show(ui, |rows| {
        let mut group = Group {
            of,
            state: &state,
            work,
            part: Some(&now),
            look: None,
        };
        if !is_root {
            rows.section("Place", |rows| group.rows(rows, PLACE));
        }
        rows.section("Size", |rows| group.rows(rows, SIZE));
        let field = matches!(now.part, Part::Field);
        if now.part.holds() || field {
            rows.section("Inside", |rows| group.rows(rows, INSIDE));
        }
        rows.section("Surface", |rows| group.rows(rows, SURFACE));
        // What texts look like goes down to those inside.
        if now.part.holds() || field || now.part == Part::Label {
            rows.section("Words", |rows| group.rows(rows, WORDS));
        }
        rows.section("Picture", |rows| {
            group.rows(rows, MOTION);
            if state.is_empty() {
                group.rows(rows, OTHERS);
            }
        });
    });
}

fn named(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, now: &PartDef) {
    let id = now.id;
    work.document
        .whole_text(rows, "Name", &now.name, |screen, to| {
            if let Some(part) = get_mut(screen, id) {
                to.trim().clone_into(&mut part.name);
            }
            Ok(())
        });
    if now.part.holds() {
        let kinds = Part::ALL
            .iter()
            .map(|(_, part)| *part)
            .filter(|part| part.holds());
        let kinds: Vec<Part> = kinds.collect();
        let names: Vec<&str> = kinds.iter().map(|part| kind_name(*part)).collect();
        let at = kinds.iter().position(|part| *part == now.part);
        work.document
            .choice(rows, "Kind", &names, at, |screen, to| {
                if let Some(part) = get_mut(screen, id) {
                    for own in part.part.own() {
                        part.values.remove(*own);
                    }
                    part.part = kinds[to];
                }
                Ok(())
            });
    }
}

/// Looks that others can share, out of what this part has for itself.
fn make_look(work: &mut Work<'_>, now: &PartDef) {
    let base = match &*now.name {
        "" => kind_name(now.part).to_lowercase(),
        name => name.to_owned(),
    };
    let name = free_look(work.document.now(), &base);
    let done = work.document.edit("Make Look", |screen| {
        let part = get(screen, now.id).ok_or("the part is gone")?;
        let (all, states) = screen.looks_of(part);
        // Where it is and what it holds stay its own.
        let own = |name: &str| {
            let place = ["left", "top", "right", "bottom", "disabled", "focus"];
            place.contains(&name) || now.part.own().contains(&name)
        };
        let look = LookDef {
            values: all.into_iter().filter(|(name, _)| !own(name)).collect(),
            states,
        };
        screen.looks.insert(name.clone(), look);
        if let Some(part) = get_mut(screen, now.id) {
            part.values.retain(|name, _| own(name));
            part.states.clear();
            part.look.clone_from(&name);
        }
        Ok(())
    });
    if done {
        *work.chosen = Chosen::Look(name);
    }
}

/// What only this kind of part has.
fn content(rows: &mut Rows<'_, '_>, group: &mut Group<'_, '_>, now: &PartDef) {
    match now.part {
        Part::Label => pieces(rows, group, now),
        Part::Image => {
            let picture = group.now("picture");
            let picture = match &picture {
                Some(Value::Text(file)) if !file.is_empty() => Some(&**file),
                _ => None,
            };
            let pictures = group.work.pictures;
            group.file(
                rows,
                "Picture",
                "picture",
                AssetKind::Texture,
                pictures,
                picture,
            );
            fit(rows, group, now);
        }
        Part::Grid => {
            let whole = || NumberSpec::whole().range(1.0, 64.0).speed(0.05);
            group.one(rows, &row("columns", "Columns", Show::Number(whole)));
        }
        Part::Scroll => group.one(rows, &row("across", "Sideways", Show::Flag)),
        Part::Toggle => group.one(rows, &row("on", "On", Show::Flag)),
        Part::Slider => {
            let any = || NumberSpec::default().range(-1e6, 1e6).decimals(0, 3);
            for (name, label) in [("value", "Value"), ("min", "Least"), ("max", "Most")] {
                group.one(rows, &row(name, label, Show::Number(any)));
            }
            group.one(rows, &row("step", "Step", Show::Number(factor)));
        }
        Part::Field => {
            for (name, label) in [("text", "Text"), ("hint", "Hint")] {
                let text = match group.now(name) {
                    Some(Value::Text(text)) => text,
                    _ => String::new(),
                };
                let (edit, text) = words_or_key(rows, label, &text, group.work.words);
                group.apply(label, name, edit, Some(Value::Text(text)));
            }
            let whole = || NumberSpec::whole().range(1.0, 1e4);
            group.one(rows, &row("limit", "Most letters", Show::Number(whole)));
            group.one(rows, &row("secret", "Shows dots", Show::Flag));
        }
        _ => {}
    }
    let controls = [Part::Button, Part::Toggle, Part::Slider, Part::Field];
    if controls.contains(&now.part) {
        group.one(rows, &row("disabled", "Disabled", Show::Flag));
        group.one(rows, &row("focus", "Focus first", Show::Flag));
    }
}

fn fit(rows: &mut Rows<'_, '_>, group: &mut Group<'_, '_>, now: &PartDef) {
    const FITS: [&str; 3] = ["contain", "cover", "fill"];
    let names = [
        "All of It",
        "Fill, Cut Off",
        "Fill, Pulled",
        "Corners Keep Shape",
    ];
    let slices = now.values.contains_key("slices");
    let at = match group.now("fit") {
        _ if slices => Some(3),
        Some(Value::Text(word)) => FITS.iter().position(|fit| *fit == word),
        _ => None,
    };
    let Of::Parts(ids) = group.of.clone() else {
        return;
    };
    group
        .work
        .document
        .choice(rows, "Fits", &names, at, |screen, to| {
            for id in &ids {
                let Some(part) = get_mut(screen, *id) else {
                    continue;
                };
                part.values.remove("fit");
                part.values.remove("slices");
                match FITS.get(to) {
                    Some(&"contain") => {}
                    Some(word) => {
                        part.values.insert("fit".to_owned(), (*word).into());
                    }
                    None => {
                        part.values.insert("slices".to_owned(), [16.0; 4].into());
                    }
                }
            }
            Ok(())
        });
    if slices {
        group.four(
            rows,
            "Corner pixels",
            "slices",
            ["L", "T", "R", "B"],
            units(),
        );
    }
    let part = Show::Four(["X", "Y", "W", "H"]);
    if let Show::Four(letters) = part {
        group.four(
            rows,
            "Part of it",
            "part",
            letters,
            factor().range(0.0, 1.0),
        );
    }
}

/// Rows for words that stand in the screen, or for the key of a text that every language has and
/// its values. Gives back what the text is now.
fn words_or_key(
    rows: &mut Rows<'_, '_>,
    label: &str,
    text: &str,
    book: &Arc<Book>,
) -> (Edit, String) {
    let slot = format!("{label} key");
    let keys = |rows: &mut Rows<'_, '_>, now: Option<&str>| {
        let source = book.table(book.source());
        let available: Vec<&str> = (source.iter())
            .flat_map(|table| table.texts.keys().map(String::as_str))
            .collect();
        let spec = AssetSpec {
            kind: "text",
            icon: Icon::Letter,
            available: &available,
        };
        let mut values = [now.map(str::to_owned)];
        let edit = rows.asset(&slot, &mut values, spec);
        let [to] = values;
        (edit, to)
    };
    let Some((key, mut values)) = words::taken_apart(text) else {
        let mut all = [text.to_owned()];
        let edit = rows.text(label, &mut all, None);
        let [text] = all;
        if !edit.any() && !book.is_empty() {
            let (picked, key) = keys(rows, None);
            if let Some(key) = key.filter(|_| picked.any()) {
                return (picked, words::live(&key, &BTreeMap::new()));
            }
        }
        return (edit, text);
    };
    let (edit, to) = keys(rows, Some(&key));
    if edit.any() {
        let text = match to {
            // The same words, for this screen alone.
            None => Reader::new(book.clone(), None).show(text).into_owned(),
            Some(key) => words::live(&key, &values),
        };
        return (edit, text);
    }
    let source = book.table(book.source());
    let message = source.and_then(|table| Message::read(&table.texts.get(&key)?.text).ok());
    let mut done = Edit::NONE;
    for name in message.iter().flat_map(Message::values) {
        let mut now = [match values.get(name) {
            Some(words::Value::Number(number)) => number.to_string(),
            Some(words::Value::Text(text)) => text.clone(),
            _ => String::new(),
        }];
        let edit = rows.text(&format!("{label} {{{name}}}"), &mut now, None);
        if edit.any() {
            let [now] = now;
            // Half of a number, such as `1.`, stays as it was typed.
            let value = match now.parse::<f64>() {
                Ok(number) if number.to_string() == now => words::Value::Number(number),
                _ => words::Value::Text(now),
            };
            values.insert(name.to_owned(), value);
            done = edit;
        }
    }
    (done, words::live(&key, &values))
}

/// The words of a label. Several pieces can have looks of their own.
fn pieces(rows: &mut Rows<'_, '_>, group: &mut Group<'_, '_>, now: &PartDef) {
    let Of::Parts(ids) = &group.of else {
        return;
    };
    let ids = ids.clone();
    let book = group.work.words;
    let document = &mut *group.work.document;
    if now.text.len() <= 1 {
        let text = now.text.first().map_or("", |piece| &piece.text);
        let (edit, text) = words_or_key(rows, "Words", text, book);
        document.apply("Text", edit, |screen| {
            for id in &ids {
                if let Some(part) = get_mut(screen, *id) {
                    set_text(part, &text);
                }
            }
            Ok(())
        });
    } else {
        let id = now.id;
        for (at, piece) in now.text.iter().enumerate() {
            let label = format!("Piece {}", at + 1);
            let (edit, text) = words_or_key(rows, &label, &piece.text, book);
            document.apply("Text", edit, |screen| {
                let piece = get_mut(screen, id).and_then(|part| part.text.get_mut(at));
                if let Some(piece) = piece {
                    text.clone_into(&mut piece.text);
                }
                Ok(())
            });
            let read = |name: &str| match piece.values.get(name).map(|v| Prop::parse(name, v)) {
                Some(Some(Ok(Prop::Color(color)))) => linear(color),
                _ => [1.0; 4],
            };
            let mut colors = [read("color")];
            let edit = rows.color(
                &format!("{label} color"),
                &mut colors,
                COLOR,
                Some([1.0; 4]),
            );
            document.apply("Text Color", edit, |screen| {
                let piece = get_mut(screen, id).and_then(|part| part.text.get_mut(at));
                if let Some(piece) = piece {
                    if colors[0] == [1.0; 4] {
                        piece.values.remove("color");
                    } else {
                        piece
                            .values
                            .insert("color".to_owned(), as_written(colors[0]));
                    }
                }
                Ok(())
            });
            let bold = piece
                .values
                .get("weight")
                .is_some_and(|v| number(Some(v)) >= 600.0);
            document.toggle(rows, &format!("{label} bold"), bold, |screen, to| {
                let piece = get_mut(screen, id).and_then(|part| part.text.get_mut(at));
                if let Some(piece) = piece {
                    piece.values.remove("weight");
                    if to {
                        piece.values.insert("weight".to_owned(), 700.0.into());
                    }
                }
            });
        }
    }
    if ids.len() > 1 {
        return;
    }
    let id = now.id;
    rows.ui().horizontal(|ui| {
        if ui.add(Button::new("Add Piece").icon(Icon::Plus)).clicked() {
            document.edit("Add Piece", |screen| {
                if let Some(part) = get_mut(screen, id) {
                    part.text.push(PieceDef {
                        text: " more".to_owned(),
                        values: Values::new(),
                    });
                }
                Ok(())
            });
        }
        if now.text.len() > 1 && ui.add(Button::new("Remove Last")).clicked() {
            document.edit("Remove Piece", |screen| {
                if let Some(part) = get_mut(screen, id) {
                    part.text.pop();
                }
                Ok(())
            });
        }
    });
}

/// Rows about the same parts in the same state.
struct Group<'a, 'w> {
    of: Of,
    state: &'a str,
    work: &'a mut Work<'w>,
    part: Option<&'a PartDef>,
    look: Option<&'a LookDef>,
}

impl Group<'_, '_> {
    fn usual(&self, name: &str) -> Option<Value> {
        match (self.part, self.look) {
            (Some(part), _) => usual(self.work.document.now(), part, self.state, name),
            (None, Some(look)) => usual_in_look(look, self.state, name),
            _ => None,
        }
    }

    fn own(&self, name: &str) -> Option<Value> {
        let (values, states) = match (self.part, self.look) {
            (Some(part), _) => (&part.values, &part.states),
            (None, Some(look)) => (&look.values, &look.states),
            _ => return None,
        };
        let group = match self.state {
            "" => Some(values),
            state => states.get(state),
        };
        group?.get(name).cloned()
    }

    /// The value that holds.
    fn now(&self, name: &str) -> Option<Value> {
        self.own(name).or_else(|| self.usual(name))
    }

    fn apply(&mut self, label: &str, name: &str, edit: Edit, value: Option<Value>) {
        let (of, state) = (&self.of, self.state);
        self.work.document.apply(label, edit, |screen| {
            set(screen, of, state, name, value.as_ref());
            Ok(())
        });
    }

    fn rows(&mut self, rows: &mut Rows<'_, '_>, list: &[Row]) {
        for row in list {
            self.one(rows, row);
        }
    }

    fn one(&mut self, rows: &mut Rows<'_, '_>, row: &Row) {
        let Row { name, label, show } = *row;
        let (now, usual) = (self.now(name), self.usual(name));
        match show {
            Show::Number(spec) => {
                let mut values = [number(now.as_ref())];
                let usual = Some(number(usual.as_ref()));
                let edit = rows.number(label, &mut values, spec(), usual);
                // Nothing stands for no shape of its own.
                let none = name == "aspect" && values[0] <= 0.0;
                let value = (!none).then_some(Value::Number(values[0] as f32));
                self.apply(label, name, edit, value);
            }
            Show::Flag => {
                let on = |value: Option<Value>| value == Some(Value::Flag(true));
                let mut values = [on(now)];
                let edit = rows.toggle(label, &mut values, Some(on(usual)));
                self.apply(label, name, edit, Some(Value::Flag(values[0])));
            }
            Show::Words(words) => self.words(rows, label, name, words, (now, usual)),
            Show::Length => self.length(rows, label, name, now),
            Show::Two => {
                let spec = if name == "offset" {
                    any_units()
                } else {
                    units()
                };
                let mut values = [numbers::<2>(now.as_ref())];
                let usual = numbers::<2>(usual.as_ref());
                let edit = rows.vector(label, &mut values, spec, Some(usual));
                self.apply(label, name, edit, Some(short(values[0])));
            }
            Show::Four(letters) => {
                // All four at once, and below that each of them.
                let spec = if name == "margin" {
                    any_units()
                } else {
                    units()
                };
                let mut all = numbers::<4>(now.as_ref());
                let edit = rows.number(label, &mut all, spec, None);
                self.apply(label, name, edit, Some(short(all)));
                self.four(rows, "", name, letters, spec);
            }
            Show::Color => {
                let read = |value: Option<&Value>| linear(fill_of(value).from);
                let mut values = [read(now.as_ref())];
                let usual = read(usual.as_ref());
                let edit = rows.color(label, &mut values, COLOR, Some(usual));
                self.apply(label, name, edit, Some(as_written(values[0])));
            }
            Show::Fill => self.fill(rows, label, name, (now, usual)),
            Show::Shadow => self.shadow(rows, label, name, (now, usual)),
            Show::Font => {
                let file = match &now {
                    Some(Value::Text(file)) if !file.is_empty() => Some(&**file),
                    _ => None,
                };
                let fonts = self.work.fonts;
                self.file(rows, label, name, AssetKind::Font, fonts, file);
            }
        }
    }

    fn words(
        &mut self,
        rows: &mut Rows<'_, '_>,
        label: &str,
        name: &str,
        words: &[&str],
        (now, usual): (Option<Value>, Option<Value>),
    ) {
        // What does not count unless somebody says so has a word for that.
        let first = usize::from(usual.is_none());
        let none = (first == 1).then_some("As the Parent Says");
        let names: Vec<&str> = none
            .into_iter()
            .chain(words.iter().map(|w| shown(w)))
            .collect();
        let at = |value: Option<Value>| match value {
            Some(Value::Text(word)) => {
                let at = words.iter().position(|known| *known == word);
                at.map_or(0, |at| at + first)
            }
            _ => 0,
        };
        let mut values = [at(now)];
        let edit = rows.choice(label, &mut values, &names, Some(at(usual)));
        let word = values[0].checked_sub(first).and_then(|at| words.get(at));
        self.apply(label, name, edit, word.map(|word| (*word).into()));
    }

    /// A length is a number of units, a share, or left to the parts around.
    fn length(&mut self, rows: &mut Rows<'_, '_>, label: &str, name: &str, now: Option<Value>) {
        let edge = usual_in_look(&LookDef::default(), "", name).is_none();
        let kinds = [if edge { "Free" } else { "Auto" }, "Units", "Share"];
        let (kind, mut value) = match &now {
            Some(Value::Number(v)) => (1, f64::from(*v)),
            Some(Value::Text(text)) => match text.strip_suffix('%').map(str::parse::<f64>) {
                Some(Ok(share)) => (2, share / 100.0),
                _ => (0, 0.0),
            },
            _ => (0, 0.0),
        };
        let measured = self.measure(name);
        let mut noop = || {};
        let own = self.own(name).is_some();
        let reset: Option<&mut dyn FnMut()> = if own { Some(&mut noop) } else { None };
        let mut to = [kind];
        let shown = rows.row(label, reset, |ui, id, width| {
            ui.push_id(id, |ui| {
                let field = if kind == 0 { 0.0 } else { width * 0.55 };
                let gap = if kind == 0 { 0.0 } else { 3.0 };
                let mut edit = Edit::NONE;
                if kind != 0 {
                    let spec = match kind {
                        1 if edge => any_units(),
                        1 => units(),
                        _ if edge => percent().range(-10.0, 10.0),
                        _ => percent().range(0.0, 10.0),
                    };
                    let mut values = [value];
                    let field = NumberField::new(label, spec).width(field);
                    edit |= field.show(ui, &mut values).edit;
                    value = values[0];
                    ui.add_space(gap);
                }
                let kind_label = format!("{label} in");
                let rest = width - field - gap;
                edit |= choice(ui, &kind_label, &kinds, &mut to, rest).edit;
                edit
            })
            .inner
        });
        let Some((edit, was_reset)) = shown else {
            return;
        };
        if was_reset {
            self.apply(label, name, Edit::INSTANT, None);
            return;
        }
        if to[0] != kind {
            // It stays as it is on the picture.
            let (units, whole) = measured.unwrap_or((100.0, 200.0));
            value = match to[0] {
                1 => f64::from(units.round()),
                _ => f64::from((units / whole.max(1.0) * 1000.0).round() / 1000.0),
            };
        }
        let value = match to[0] {
            1 => Some(Value::Number(value as f32)),
            2 => {
                let share = (value * 1000.0).round() / 10.0;
                Some(Value::Text(format!("{share}%")))
            }
            _ if edge => None,
            _ => Some("auto".into()),
        };
        self.apply(label, name, edit, value);
    }

    /// How long this is on the picture, and what a share of it is of.
    fn measure(&self, name: &str) -> Option<(f32, f32)> {
        let ([left, top, width, height], [across, down]) = self.work.place?;
        Some(match name {
            "left" => (left, across),
            "top" => (top, down),
            "right" => (across - left - width, across),
            "bottom" => (down - top - height, down),
            _ if name.ends_with("width") => (width, across),
            _ => (height, down),
        })
    }

    fn four(
        &mut self,
        rows: &mut Rows<'_, '_>,
        label: &str,
        name: &str,
        letters: [&str; 4],
        spec: NumberSpec,
    ) {
        let mut values = numbers::<4>(self.now(name).as_ref());
        let shown = rows.row(label, None, |ui, id, width| {
            let ink = Palette::of(ui).text_weak;
            let gap = 3.0;
            let each = (width - 3.0 * gap) / 4.0;
            let mut edit = Edit::NONE;
            for (at, letter) in letters.into_iter().enumerate() {
                if at > 0 {
                    ui.add_space(gap);
                }
                let mut value = [values[at]];
                let long = format!("{name} {letter}");
                let field = NumberField::new(&long, spec).axis(letter, ink).width(each);
                let part = field.id(id.with(name).with(at)).show(ui, &mut value).edit;
                values[at] = value[0];
                edit |= part;
            }
            edit
        });
        if let Some((edit, _)) = shown {
            let label = if label.is_empty() { name } else { label };
            // Parts of a picture are always four numbers.
            let value = match name {
                "slices" | "part" => values.map(|v| v as f32).into(),
                _ => short(values),
            };
            self.apply(label, name, edit, Some(value));
        }
    }

    fn fill(
        &mut self,
        rows: &mut Rows<'_, '_>,
        label: &str,
        name: &str,
        (now, usual): (Option<Value>, Option<Value>),
    ) {
        let (now, usual) = (fill_of(now.as_ref()), fill_of(usual.as_ref()));
        let written = |fill: &Fill| Prop::Background(*fill).write().map(|(_, value)| value);
        let fades = now.from != now.to;
        let mut values = [linear(now.from)];
        let edit = rows.color(label, &mut values, COLOR, Some(linear(usual.from)));
        let from = fill_of(Some(&as_written(values[0]))).from;
        let to = if fades { now.to } else { from };
        self.apply(label, name, edit, written(&Fill { from, to, ..now }));

        let mut on = [fades];
        let edit = rows.toggle("Fades", &mut on, None);
        // Something else to begin with, or there would be nothing to see.
        let [r, g, b, a] = now.from;
        let dark = [
            r * 0.5,
            g * 0.5,
            b * 0.5,
            if a > 0.0 { a * 0.6 } else { 0.5 },
        ];
        let next = match on[0] {
            true => Fill {
                from: now.from,
                to: dark,
                angle: 90.0,
            },
            false => Fill::plain(now.from),
        };
        self.apply("Fades", name, edit, written(&next));
        if fades {
            let mut values = [linear(now.to)];
            let edit = rows.color("Fades to", &mut values, COLOR, None);
            let to = fill_of(Some(&as_written(values[0]))).from;
            self.apply("Fades to", name, edit, written(&Fill { to, ..now }));
            let mut values = [f64::from(now.angle)];
            let edit = rows.number("Direction", &mut values, degrees(), Some(90.0));
            let angle = values[0] as f32;
            self.apply("Direction", name, edit, written(&Fill { angle, ..now }));
        }
    }

    fn shadow(
        &mut self,
        rows: &mut Rows<'_, '_>,
        label: &str,
        name: &str,
        (now, usual): (Option<Value>, Option<Value>),
    ) {
        let (now, usual) = (shadow_of(now.as_ref()), shadow_of(usual.as_ref()));
        let written = |shadow: Shadow| Prop::Shadow(shadow).write().map(|(_, value)| value);
        let mut values = [linear(now.color)];
        let edit = rows.color(label, &mut values, COLOR, Some(linear(usual.color)));
        let color = fill_of(Some(&as_written(values[0]))).from;
        let mut next = Shadow { color, ..now };
        if now.color[3] == 0.0 && now.blur == 0.0 {
            // A new one can be seen.
            (next.blur, next.offset) = (16.0, [0.0, 4.0]);
        }
        self.apply(label, name, edit, written(next));
        if now.color[3] > 0.0 {
            let mut values = [f64::from(now.blur)];
            let soft = format!("{label} blur");
            let edit = rows.number(&soft, &mut values, units(), Some(f64::from(usual.blur)));
            let blur = values[0] as f32;
            self.apply(&soft, name, edit, written(Shadow { blur, ..now }));
            let mut values = [now.offset.map(f64::from)];
            let away = format!("{label} moved");
            let edit = rows.vector(&away, &mut values, any_units(), None);
            let offset = values[0].map(|v| v as f32);
            self.apply(&away, name, edit, written(Shadow { offset, ..now }));
        }
    }

    /// A slot for a file, which is written as seen from the folder of the
    /// screen.
    fn file(
        &mut self,
        rows: &mut Rows<'_, '_>,
        label: &str,
        name: &str,
        kind: AssetKind,
        files: &[String],
        now: Option<&str>,
    ) {
        let folder = trial::folder(self.work.document.path()).to_owned();
        let available: Vec<&str> = files.iter().map(String::as_str).collect();
        let icon = match kind {
            AssetKind::Font => Icon::Letter,
            _ => Icon::Image,
        };
        let spec = AssetSpec {
            kind: kind.as_str(),
            icon,
            available: &available,
        };
        let path = |file: &str| resolve_uri(&folder, file).unwrap_or_else(|| file.to_owned());
        let mut values = [now.map(path)];
        let edit = rows.asset(label, &mut values, spec);
        let [to] = values;
        let to = to.map(|path| Value::Text(relative_uri(&folder, &path)));
        self.apply(label, name, edit, to);
    }
}

/// What the picture is of, from the outside to the chosen part.
pub fn way_to(screen: &ScreenDef, id: u32) -> Vec<(u32, String)> {
    let Some(path) = crate::parts::path_of(screen, id) else {
        return Vec::new();
    };
    let steps = (0..=path.len()).filter_map(|len| screen.root.at(&path[..len]));
    steps.map(|part| (part.id, title(part))).collect()
}
