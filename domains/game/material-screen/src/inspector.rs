//! The properties of what is chosen: the material, a node, a parameter or a note. For an instance
//! they are the parameters of what it is an instance of.

use asset_db::catalog::{relative_uri, resolve_uri};
use live_link::level_document::AssetKind;
use materials::{
    As, Blend, Choice, Input, InstanceDef, MaterialDef, MaterialFile, Node, Opt, Parameter,
    ParameterKind, PictureOf, Sides, Value, Wire, Wrap, inputs_of, kind_of, outputs_of,
};
use studio_ui::controls::button::Button;
use studio_ui::controls::color::ColorSpec;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{AssetSpec, PropertyGrid, Rows};
use studio_ui::controls::text::TextField;
use studio_ui::units::Unit;
use studio_ui::{Edit, Icon, Palette, RichText, ScrollArea, Ui};

use crate::document::{Document, folder_of, nodes};
use crate::{Chosen, Files, add_reader, words};

pub struct Work<'a> {
    pub document: &'a mut Document,
    pub chosen: &'a mut Chosen,
    /// The nodes of what an instance is of.
    pub whole: Option<&'a MaterialDef>,
    pub files: &'a Files<'a>,
}

/// The shortest number that is the same `f32`.
fn tidy(value: f32) -> f64 {
    value.to_string().parse().unwrap_or(f64::from(value))
}

fn note(rows: &mut Rows<'_, '_>, text: &str) {
    let ui = rows.ui();
    let weak = Palette::of(ui).text_weak;
    ui.label(RichText::new(text).color(weak));
}

pub fn show(ui: &mut Ui, work: &mut Work<'_>) {
    ScrollArea::vertical()
        .id_salt("material properties")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            PropertyGrid::new("Properties").show(ui, |rows| {
                let def = match work.document.now() {
                    MaterialFile::Nodes(def) => def.clone(),
                    MaterialFile::Instance(def) => {
                        let def = def.clone();
                        instance(rows, work, &def);
                        return;
                    }
                };
                match work.chosen.clone() {
                    Chosen::Material => material(rows, work, &def),
                    Chosen::Nodes(ids) => match (ids.first(), ids.len()) {
                        (Some(0), 1) => material(rows, work, &def),
                        (Some(id), 1) => {
                            if let Some(node) = def.node(*id) {
                                one_node(rows, work, &def, node);
                            }
                        }
                        (_, count) => note(rows, &format!("{count} nodes are chosen.")),
                    },
                    Chosen::Note(index) => comment(rows, work, &def, index),
                    Chosen::Parameter(name) => {
                        if let Some(known) = def.parameter(&name) {
                            parameter(rows, work, known);
                        }
                    }
                }
            });
        });
}

// --- Numbers -------------------------------------------------------------------

fn spec(range: Option<[f32; 2]>) -> NumberSpec {
    let spec = NumberSpec::default().decimals(0, 4);
    match range {
        Some([low, high]) if high > low => {
            let (low, high) = (tidy(low), tidy(high));
            spec.range(low, high).speed((high - low) / 200.0)
        }
        _ => spec.speed(0.01),
    }
}

/// Rows for one to four numbers. Says what they are now if somebody changed them.
fn numbers(
    rows: &mut Rows<'_, '_>,
    name: &str,
    now: &[f32],
    usual: Option<&[f32]>,
    range: Option<[f32; 2]>,
    color: bool,
) -> (Edit, Vec<f32>) {
    fn all<const N: usize>(from: &[f32]) -> [f64; N] {
        std::array::from_fn(|i| tidy(*from.get(i).or(from.first()).unwrap_or(&0.0)))
    }
    fn vector<const N: usize>(
        rows: &mut Rows<'_, '_>,
        name: &str,
        now: &[f32],
        usual: Option<&[f32]>,
    ) -> (Edit, Vec<f32>) {
        let mut values = [all::<N>(now)];
        let usual = usual.map(all::<N>);
        let edit = rows.vector(name, &mut values, spec(None), usual);
        (edit, values[0].iter().map(|v| *v as f32).collect())
    }
    if color {
        let full = |from: &[f32]| {
            let at = |i: usize| *from.get(i).or(from.first()).unwrap_or(&0.0);
            let alpha = from.get(3).copied().unwrap_or(1.0);
            [at(0), at(1), at(2), alpha]
        };
        let mut values = [full(now)];
        let looks = ColorSpec {
            alpha: now.len() == 4,
            hdr: true,
        };
        let edit = rows.color(name, &mut values, looks, usual.map(full));
        let count = now.len().max(3);
        return (edit, values[0][..count].to_vec());
    }
    match now.len() {
        0 | 1 => {
            let mut values = [all::<1>(now)[0]];
            let usual = usual.map(|usual| all::<1>(usual)[0]);
            let edit = match range {
                Some(_) => rows.slider(name, &mut values, spec(range), usual),
                None => rows.number(name, &mut values, spec(None), usual),
            };
            (edit, vec![values[0] as f32])
        }
        2 => vector::<2>(rows, name, now, usual),
        3 => vector::<3>(rows, name, now, usual),
        _ => vector::<4>(rows, name, now, usual),
    }
}

// --- The material --------------------------------------------------------------

type Field<T> = fn(&mut MaterialDef) -> &mut T;

fn choice<T: PartialEq + Copy>(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    name: &str,
    all: &[(&str, T)],
    now: T,
    set: Field<T>,
) {
    let names: Vec<&str> = all.iter().map(|(name, _)| *name).collect();
    let at = all.iter().position(|(_, value)| *value == now);
    work.document.choice(rows, name, &names, at, |file, at| {
        nodes(|def| {
            *set(def) = all[at].1;
            Ok(())
        })(file)
    });
}

fn material(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, def: &MaterialDef) {
    rows.section("Material", |rows| {
        let blends = [
            ("Solid", Blend::Solid),
            ("With holes", Blend::Cut),
            ("See-through", Blend::Blended),
            ("As the model", Blend::Own),
        ];
        choice(rows, work, "Covers", &blends, def.blend, |d| &mut d.blend);
        if def.blend == Blend::Cut {
            let mut values = [tidy(def.cut)];
            let edit = rows.slider(
                "Hole below alpha",
                &mut values,
                spec(Some([0.0, 1.0])),
                Some(0.5),
            );
            let cut = values[0] as f32;
            let set = nodes(|def| {
                def.cut = cut;
                Ok(())
            });
            work.document.apply("Hole below alpha", edit, set);
        }
        let sides = [
            ("As the model", Sides::Own),
            ("Front only", Sides::Front),
            ("Both", Sides::Both),
        ];
        choice(rows, work, "Sides", &sides, def.sides, |d| &mut d.sides);
        let mut values = [def.unlit];
        let edit = rows.toggle("Without light", &mut values, Some(false));
        let set = nodes(|def| {
            def.unlit = values[0];
            Ok(())
        });
        work.document.apply("Without light", edit, set);
        if def.output.is_given("offset") {
            let metres = NumberSpec::default().range(0.0, 1000.0).decimals(0, 3);
            let mut values = [tidy(def.reach)];
            let edit = rows.number(
                "Moves at most",
                &mut values,
                metres.unit(Unit::LENGTH),
                Some(0.0),
            );
            let reach = values[0] as f32;
            let set = nodes(|def| {
                def.reach = reach;
                Ok(())
            });
            work.document.apply("Moves at most", edit, set);
            if def.reach == 0.0 {
                note(rows, "0 stands for one metre.");
            }
        }
    });
    inputs(rows, work, def, &def.output, "Result");
    touch(rows, work, def);
}

type File = fn(&mut MaterialDef) -> &mut Option<String>;

/// What it is like to step on it or to hit it.
fn touch(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, def: &MaterialDef) {
    rows.section("Touch", |rows| {
        let mut values = [def.touch.grip.is_some()];
        let edit = rows.toggle("Own tyre grip", &mut values, Some(false));
        let set = nodes(|def| {
            def.touch.grip = values[0].then_some(1.0);
            Ok(())
        });
        work.document.apply("Own tyre grip", edit, set);
        if let Some(grip) = def.touch.grip {
            let range = Some([0.0, 2.0]);
            let (edit, now) = numbers(rows, "Tyre grip", &[grip], Some(&[1.0]), range, false);
            let set = nodes(|def| {
                def.touch.grip = now.first().copied();
                Ok(())
            });
            work.document.apply("Tyre grip", edit, set);
        }
        let slots: [(&str, AssetKind, Icon, File); 3] = [
            ("Step sound", AssetKind::Sound, Icon::Sound, |def| {
                &mut def.touch.step
            }),
            ("Hit sound", AssetKind::Sound, Icon::Sound, |def| {
                &mut def.touch.hit
            }),
            ("Dust", AssetKind::Effect, Icon::Sparks, |def| {
                &mut def.touch.dust
            }),
        ];
        for (name, kind, icon, of) in slots {
            let now = of(&mut def.clone()).take();
            let files = match kind {
                AssetKind::Sound => work.files.sounds,
                _ => work.files.effects,
            };
            slot(
                rows,
                work,
                name,
                now.as_deref(),
                (kind, icon, files),
                |file| {
                    nodes(move |def| {
                        *of(def) = file;
                        Ok(())
                    })
                },
            );
        }
        note(
            rows,
            "Scripts find these where something steps on it or hits it. Without a grip of its own, \
             tyres hold by the friction of the collider.",
        );
    });
}

// --- Nodes ---------------------------------------------------------------------

fn one_node(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, def: &MaterialDef, node: &Node) {
    let kind = kind_of(&node.kind);
    let id = node.id;
    rows.section(kind.map_or("Node", |kind| kind.title), |rows| {
        if let Some(kind) = kind {
            note(rows, &format!("{}.", kind.about));
        }
        work.document
            .whole_text(rows, "Name", &node.name, |file, name| {
                nodes(|def| {
                    if let Some(node) = def.node_mut(id) {
                        node.name = name;
                    }
                    Ok(())
                })(file)
            });
        for option in kind.map_or(&[][..], |kind| kind.options) {
            choose(rows, work, def, node, option);
        }
    });
    inputs(rows, work, def, node, "Values");
    rows.section("Position", |rows| {
        let at = node.at;
        let (edit, now) = numbers(rows, "Place", &at, None, None, false);
        let set = nodes(|def| {
            if let (Some(node), [x, y]) = (def.node_mut(id), &now[..]) {
                node.at = [*x, *y];
            }
            Ok(())
        });
        work.document.apply("Move", edit, set);
    });
}

fn set_text(
    id: u32,
    option: &'static str,
    text: Option<String>,
) -> impl FnOnce(&mut MaterialFile) -> Result<(), String> {
    nodes(move |def| {
        if let Some(node) = def.node_mut(id) {
            match text {
                Some(text) => node.set.insert(option.to_owned(), Value::Text(text)),
                None => node.set.remove(option),
            };
        }
        Ok(())
    })
}

/// A field of a node that is not a number.
fn choose(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    def: &MaterialDef,
    node: &Node,
    option: &'static Opt,
) {
    let (id, now) = (node.id, node.text(option.name));
    let (name, title) = (option.name, option.title);
    match option.choice {
        Choice::Words(all) => {
            // A parameter that is a picture says it itself.
            let mut pictures = node.picture_options();
            if name == "as" && pictures.any(|option| def.parameter(node.text(option)).is_some()) {
                return;
            }
            let names: Vec<&str> = all.iter().map(|(word, _)| *word).collect();
            let at = names.iter().position(|word| *word == now);
            work.document.choice(rows, title, &names, at, |file, at| {
                set_text(id, name, Some(names[at].to_owned()))(file)
            });
        }
        Choice::Parameter => {
            let all = def.parameters.iter();
            let all = all.filter(|p| !matches!(p.kind, ParameterKind::Picture(_)));
            let names: Vec<String> = all.map(|p| p.name.clone()).collect();
            let at = names.iter().position(|name| name == now);
            let shown: Vec<&str> = names.iter().map(String::as_str).collect();
            work.document.choice(rows, title, &shown, at, |file, at| {
                set_text(id, name, Some(names[at].clone()))(file)
            });
            let known = def.parameter(now);
            if known.is_some() && button(rows, "Change the Parameter") {
                *work.chosen = Chosen::Parameter(now.to_owned());
            }
        }
        Choice::Picture => picture(rows, work, def, id, option, now),
        Choice::Names => {
            work.document.whole_text(rows, title, now, |file, text| {
                set_text(id, name, Some(text))(file)
            });
            note(
                rows,
                "Names with a comma between them, each with one of number two vector color, \
                 such as: height number, tint color",
            );
        }
        Choice::Code => code(rows, work, title, now, |text| {
            set_text(id, name, Some(text))
        }),
    }
}

fn button(rows: &mut Rows<'_, '_>, name: &str) -> bool {
    rows.ui().add(Button::new(name)).clicked()
}

/// Lines of text over the whole width. They count once somebody leaves the field, because the
/// shader has to be made again.
fn code<F: FnOnce(&mut MaterialFile) -> Result<(), String>>(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    title: &str,
    now: &str,
    set: impl FnOnce(String) -> F,
) {
    let ui = rows.ui();
    let id = ui.scope_id().with("own code");
    let kept = id.with("typed");
    let mut text = ui
        .data(|data| data.get_temp::<String>(kept))
        .unwrap_or_else(|| now.to_owned());
    let field = TextField::new(title).code().lines(8).id(id);
    let edit = field.show(ui, &mut text).edit;
    if edit.committed || edit.cancelled {
        ui.data_mut(|data| data.remove::<String>(kept));
    } else if edit.any() {
        ui.data_mut(|data| data.insert_temp(kept, text.clone()));
    }
    let edit = Edit::instant_if(edit.committed && text != now);
    work.document.apply(title, edit, set(text));
    note(
        rows,
        "WGSL that ends with `return`. It knows its inputs by their names, `at.world`, `at.normal`, \
         `at.uv`, `at.seconds` and the rest of `at`.",
    );
}

/// A picture is a file, or a parameter that others can change.
fn picture(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    def: &MaterialDef,
    id: u32,
    option: &'static Opt,
    now: &str,
) {
    // With several of them, each says which one it is.
    let from = match option.name {
        "picture" => "From".to_owned(),
        _ => format!("{} from", option.title),
    };
    let all = def.parameters.iter();
    let all = all.filter(|p| matches!(p.kind, ParameterKind::Picture(_)));
    let names: Vec<String> = all.map(|p| p.name.clone()).collect();
    let named = names.iter().any(|name| name == now);
    if !names.is_empty() {
        let mut shown = vec!["A file"];
        shown.extend(names.iter().map(String::as_str));
        let at = names.iter().position(|name| name == now);
        let at = Some(at.map_or(0, |at| at + 1));
        work.document.choice(rows, &from, &shown, at, |file, at| {
            let name = at.checked_sub(1).map(|at| names[at].clone());
            set_text(id, option.name, name)(file)
        });
    }
    if named {
        if button(rows, "Change the Parameter") {
            *work.chosen = Chosen::Parameter(now.to_owned());
        }
        return;
    }
    let file = Some(now).filter(|now| !now.is_empty());
    slot(rows, work, option.title, file, pictures(work), |text| {
        set_text(id, option.name, text)
    });
}

fn pictures<'a>(work: &Work<'a>) -> (AssetKind, Icon, &'a [String]) {
    (AssetKind::Texture, Icon::Image, work.files.pictures)
}

/// A slot for a file, such as a picture. The material says where it is from its own folder.
fn slot<F: FnOnce(&mut MaterialFile) -> Result<(), String>>(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    name: &str,
    now: Option<&str>,
    (kind, icon, files): (AssetKind, Icon, &[String]),
    set: impl FnOnce(Option<String>) -> F,
) {
    let folder = folder_of(work.document.path()).to_owned();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let spec = AssetSpec {
        kind: kind.as_str(),
        icon,
        available: &files,
    };
    // Something outside the project shows as it is written.
    let shown = now.map(|file| resolve_uri(&folder, file).unwrap_or_else(|| file.to_owned()));
    work.document
        .file(rows, name, spec, shown.as_deref(), |file, to| {
            set(to.map(|path| relative_uri(&folder, &path)))(file)
        });
}

/// What an input is when nothing is connected to it, and what is connected.
fn inputs(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    def: &MaterialDef,
    node: &Node,
    title: &str,
) {
    let all = inputs_of(node);
    if all.is_empty() {
        return;
    }
    let id = node.id;
    let free = all.iter().filter(|(name, input)| {
        !node.wires.contains_key(name) && words::numbers(node, name, input).is_some()
    });
    let free: Vec<_> = free.collect();
    if !free.is_empty() {
        rows.section(title, |rows| {
            for (name, input) in free {
                value(rows, work, node, name, input);
            }
        });
    }
    rows.section("Connected With", |rows| {
        // Whatever this node leads to would make a circle.
        let sources = def.nodes.iter().filter(|from| !def.leads_to(id, from.id));
        let sources: Vec<Wire> = sources
            .flat_map(|from| {
                let ports = outputs_of(from).iter();
                ports.map(|port| Wire {
                    node: from.id,
                    output: port.name.to_owned(),
                })
            })
            .collect();
        let mut names = vec!["Nothing".to_owned()];
        names.extend(sources.iter().map(|wire| words::wire(def, wire)));
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        for (name, input) in &all {
            let now = node.wires.get(name);
            let first = |wire: &Wire| {
                let from = def.node(wire.node);
                let from = from.and_then(|from| outputs_of(from).first());
                from.map_or("", |port| port.name)
            };
            let at = match now {
                None => Some(0),
                Some(now) => {
                    let output = match now.output.as_str() {
                        "" => first(now),
                        output => output,
                    };
                    let same = |wire: &Wire| wire.node == now.node && wire.output == output;
                    sources.iter().position(same).map(|at| at + 1)
                }
            };
            let title = format!("{} from", words::input_title(name, input));
            work.document.choice(rows, &title, &names, at, |file, at| {
                nodes(|def| match at.checked_sub(1) {
                    Some(at) => def.connect(sources[at].clone(), id, name),
                    None => {
                        if let Some(node) = def.node_mut(id) {
                            node.wires.remove(name);
                        }
                        Ok(())
                    }
                })(file)
            });
        }
    });
}

fn value(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, node: &Node, name: &str, input: &Input) {
    let Some(now) = words::numbers(node, name, input) else {
        return;
    };
    let usual = match input.usual {
        materials::Usual::Numbers(usual) => Some(usual),
        _ => None,
    };
    let title = words::input_title(name, input);
    let id = node.id;
    let (edit, to) = numbers(rows, title, now, usual, input.range, input.color);
    let set = nodes(|def| {
        if let Some(node) = def.node_mut(id) {
            // The usual value is not in the file.
            if usual == Some(&to[..]) {
                node.set.remove(name);
            } else {
                node.set.insert(name.to_owned(), Value::of(&to));
            }
        }
        Ok(())
    });
    work.document.apply(title, edit, set);
    // One number may stand for more, such as a place that a mix goes to.
    if input.width == materials::Width::Any && !input.color {
        let counts = ["One", "Two", "Three", "Four"];
        let count = now.len().clamp(1, 4) - 1;
        let row = format!("{title} has");
        let now = now.to_vec();
        work.document
            .choice(rows, &row, &counts, Some(count), |file, to| {
                nodes(|def| {
                    let last = now.last().copied().unwrap_or(0.0);
                    let mut to_have = now.clone();
                    to_have.resize(to + 1, last);
                    if let Some(node) = def.node_mut(id) {
                        node.set.insert(name.to_owned(), Value::of(&to_have));
                    }
                    Ok(())
                })(file)
            });
    }
}

// --- Notes ---------------------------------------------------------------------

fn comment(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, def: &MaterialDef, index: usize) {
    let Some(known) = def.notes.get(index) else {
        return;
    };
    rows.section("Note", |rows| {
        work.document
            .whole_text(rows, "Text", &known.text, |file, text| {
                nodes(|def| {
                    if let Some(note) = def.notes.get_mut(index) {
                        note.text = text;
                    }
                    Ok(())
                })(file)
            });
        let mut change = |name: &str, now: &[f32], color, set: fn(&mut materials::Note, &[f32])| {
            let (edit, to) = numbers(rows, name, now, None, None, color);
            let set = nodes(|def| {
                if let Some(note) = def.notes.get_mut(index) {
                    set(note, &to);
                }
                Ok(())
            });
            work.document.apply(name, edit, set);
        };
        change("Color", &known.color, true, |note, to| {
            note.color.copy_from_slice(&to[..3]);
        });
        change("Place", &known.at, false, |note, to| {
            note.at.copy_from_slice(to);
        });
        change("Size", &known.size, false, |note, to| {
            note.size = [to[0].max(40.0), to[1].max(40.0)];
        });
    });
}

// --- Parameters ----------------------------------------------------------------

/// A change of one parameter.
fn of_parameter(
    name: &str,
    change: impl FnOnce(&mut Parameter),
) -> impl FnOnce(&mut MaterialFile) -> Result<(), String> {
    nodes(move |def| {
        if let Some(found) = def.parameters.iter_mut().find(|p| p.name == name) {
            change(found);
        }
        Ok(())
    })
}

fn parameter(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, known: &Parameter) {
    let name = known.name.as_str();
    rows.section("Parameter", |rows| {
        let mut renamed = None;
        work.document.whole_text(rows, "Name", name, |file, to| {
            nodes(|def| def.rename(name, &to))(file)?;
            renamed = Some(to);
            Ok(())
        });
        if let Some(to) = renamed {
            // The rest of this frame still shows the old one.
            *work.chosen = Chosen::Parameter(to);
            return;
        }
        work.document
            .whole_text(rows, "About", &known.about, |file, to| {
                of_parameter(name, |p| p.about = to)(file)
            });
        let kinds = ["Number", "Color", "Direction or Place", "Picture"];
        let at = match known.kind {
            ParameterKind::Number { .. } => 0,
            ParameterKind::Color { .. } => 1,
            ParameterKind::Vector { .. } => 2,
            ParameterKind::Picture(_) => 3,
        };
        work.document
            .choice(rows, "Kind", &kinds, Some(at), |file, to| {
                of_parameter(name, |p| {
                    if to != at {
                        p.kind = other_kind(&p.kind, to);
                    }
                })(file)
            });
        of_kind(rows, work, known);
        if button(rows, "Add a Node That Reads It") {
            let mut new = None;
            let done = work.document.edit(
                &format!("Add {name}"),
                nodes(|def| {
                    // Left of everything, where wires begin.
                    let left = def.all().map(|node| node.at[0]).fold(0.0, f32::min);
                    let top = def.output.at[1];
                    new = Some(add_reader(def, name, [left - 240.0, top]));
                    Ok(())
                }),
            );
            if let Some(id) = new.filter(|_| done) {
                *work.chosen = Chosen::Nodes([id].into());
            }
        }
    });
}

/// The same value as another kind, as far as that goes.
fn other_kind(now: &ParameterKind, to: usize) -> ParameterKind {
    let numbers = now.numbers();
    let at = |i: usize| numbers.get(i).or(numbers.first()).copied().unwrap_or(0.5);
    match to {
        0 => ParameterKind::Number {
            value: at(0),
            range: None,
        },
        1 => ParameterKind::Color {
            value: [at(0), at(1), at(2), 1.0],
        },
        2 => ParameterKind::Vector {
            value: [at(0), at(1), at(2)],
        },
        _ => ParameterKind::Picture(PictureOf {
            file: None,
            shows: As::Color,
            wrap: Wrap::Repeat,
        }),
    }
}

fn of_kind(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, known: &Parameter) {
    let name = known.name.as_str();
    let limits = match &known.kind {
        ParameterKind::Picture(now) => {
            slot(
                rows,
                work,
                "Picture",
                now.file.as_deref(),
                pictures(work),
                |to| {
                    of_parameter(name, |p| {
                        if let ParameterKind::Picture(picture) = &mut p.kind {
                            picture.file = to;
                        }
                    })
                },
            );
            let shows = [As::Color, As::Data, As::Relief];
            let words = ["Colors", "Numbers", "Relief"];
            let at = shows.iter().position(|shows| *shows == now.shows);
            work.document
                .choice(rows, "Read as", &words, at, |file, at| {
                    of_parameter(name, |p| {
                        if let ParameterKind::Picture(picture) = &mut p.kind {
                            picture.shows = shows[at];
                        }
                    })(file)
                });
            let wraps = [Wrap::Repeat, Wrap::Mirror, Wrap::Clamp];
            let words = ["Repeats", "Mirrored", "Its edges go on"];
            let at = wraps.iter().position(|wrap| *wrap == now.wrap);
            work.document
                .choice(rows, "Beyond its edge", &words, at, |file, at| {
                    of_parameter(name, |p| {
                        if let ParameterKind::Picture(picture) = &mut p.kind {
                            picture.wrap = wraps[at];
                        }
                    })(file)
                });
            return;
        }
        ParameterKind::Number { range, .. } => Some(*range),
        _ => None,
    };
    let color = matches!(known.kind, ParameterKind::Color { .. });
    let range = limits.flatten();
    let (edit, to) = numbers(rows, "Value", known.kind.numbers(), None, range, color);
    let set = of_parameter(name, |p| {
        p.kind.give(&Value::of(&to));
    });
    work.document.apply("Value", edit, set);
    let Some(now) = limits else {
        return;
    };
    let set_range = |to: Option<[f32; 2]>| {
        of_parameter(name, move |p| {
            if let ParameterKind::Number { range, value } = &mut p.kind {
                *range = to;
                if let Some([low, high]) = to {
                    *value = value.max(low).min(high);
                }
            }
        })
    };
    let mut values = [now.is_some()];
    let edit = rows.toggle("Has limits", &mut values, None);
    let to = values[0].then_some([0.0, 1.0]);
    work.document.apply("Has limits", edit, set_range(to));
    if let Some(now) = now {
        let mut values = [now.map(tidy)];
        let edit = rows.between("Limits", &mut values, spec(None), None);
        let to = values[0].map(|v| v as f32);
        work.document.apply("Limits", edit, set_range(Some(to)));
    }
}

// --- Instances -----------------------------------------------------------------

/// A change of the values of an instance.
fn given(
    change: impl FnOnce(&mut InstanceDef),
) -> impl FnOnce(&mut MaterialFile) -> Result<(), String> {
    |file| {
        if let MaterialFile::Instance(def) = file {
            change(def);
        }
        Ok(())
    }
}

fn instance(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, def: &InstanceDef) {
    let folder = folder_of(work.document.path()).to_owned();
    rows.section("Instance", |rows| {
        let own = work.document.path().to_owned();
        let files = work.files.materials.iter().map(String::as_str);
        let files: Vec<&str> = files.filter(|file| *file != own).collect();
        let spec = AssetSpec {
            kind: AssetKind::Material.as_str(),
            icon: Icon::Material,
            available: &files,
        };
        let shown = resolve_uri(&folder, &def.of).unwrap_or_else(|| def.of.clone());
        work.document
            .file(rows, "Of", spec, Some(&shown), |file, to| {
                let to = to.ok_or("an instance has to be of something")?;
                given(|def| def.of = relative_uri(&folder, &to))(file)
            });
    });
    let Some(whole) = work.whole else {
        return;
    };
    rows.section("Values", |rows| {
        if whole.parameters.is_empty() {
            note(rows, "What it is an instance of has no parameters.");
        }
        for known in &whole.parameters {
            instance_value(rows, work, def, known);
        }
        for name in def.values.keys() {
            if whole.parameter(name).is_none()
                && button(rows, &format!("Forget {name}, Which Is Not There"))
            {
                work.document.edit(
                    &format!("Forget {name}"),
                    given(|def| {
                        def.values.remove(name);
                    }),
                );
            }
        }
    });
}

fn instance_value(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    def: &InstanceDef,
    known: &Parameter,
) {
    let name = known.name.as_str();
    let is_given = def.values.contains_key(name);
    match &known.kind {
        ParameterKind::Picture(now) => {
            // The path of the other file is from the project folder here.
            let own = def.values.get(name).and_then(Value::text);
            let folder = folder_of(work.document.path()).to_owned();
            let inherited = now.file.as_deref().map(|path| relative_uri(&folder, path));
            let shown = own.map(str::to_owned).or(inherited);
            let shown = shown.filter(|file| !file.is_empty());
            slot(rows, work, name, shown.as_deref(), pictures(work), |to| {
                given(|def| {
                    let to = Value::Text(to.unwrap_or_default());
                    def.values.insert(name.to_owned(), to);
                })
            });
        }
        kind => {
            let color = matches!(kind, ParameterKind::Color { .. });
            let range = match kind {
                ParameterKind::Number { range, .. } => *range,
                _ => None,
            };
            let (edit, to) = numbers(rows, name, kind.numbers(), None, range, color);
            let set = given(|def| {
                def.values.insert(name.to_owned(), Value::of(&to));
            });
            work.document.apply(name, edit, set);
        }
    }
    if is_given && button(rows, &format!("{name} as Before")) {
        work.document.edit(
            &format!("{name} as Before"),
            given(|def| {
                def.values.remove(name);
            }),
        );
    }
}
