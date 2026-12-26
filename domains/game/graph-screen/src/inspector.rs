//! The properties of what is chosen in the graph.

use animation_core::AnimError;
use animation_core::RootMotionDef;
use animation_core::graph_def::{
    AdditiveReference, CompareOp, ConditionDef, DangleDef, EaseDef, FootDef, GraphDef, LayerDef,
    LayerMode, MachineDef, MaskDef, MotionDef, ParameterDef, ParameterKind, StateDef,
    TransitionBlend, TransitionDef,
};
use animation_core::graph_edit::Part;
use game_runtime::world::Rig;
use studio_ui::controls::button::Button;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{PropertyGrid, Rows};
use studio_ui::{Icon, Palette, RichText, ScrollArea, Ui};

use crate::canvas::{add_transition, reason, shortened};
use crate::document::Document;
use crate::figure::Trial;
use crate::{Chosen, words};

mod clip;
pub mod search;
mod space;

/// What rows need to show and change parts of the graph.
pub struct Work<'a> {
    pub document: &'a mut Document,
    pub chosen: &'a mut Chosen,
    pub trial: &'a mut Trial,
    /// The machine on the canvas.
    pub machine: &'a str,
    /// Paths of the models in the project.
    pub models: &'a [String],
}

const NONE: &str = "None";

fn seconds() -> NumberSpec {
    NumberSpec::default()
        .range(0.0, 1e4)
        .speed(0.01)
        .decimals(0, 3)
}

fn plain() -> NumberSpec {
    NumberSpec::default().speed(0.02).decimals(0, 3)
}

fn share() -> NumberSpec {
    NumberSpec::percent()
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

impl Work<'_> {
    /// The name of a part, which changes everywhere.
    fn name(&mut self, rows: &mut Rows<'_, '_>, part: Part<'_>) {
        let mut names = [part.name().to_owned()];
        let edit = rows.whole_text("Name", &mut names);
        if !edit.committed {
            return;
        }
        let [to] = names;
        let to = to.trim();
        if self.document.edit("Rename", |graph| graph.rename(part, to)) {
            self.chosen.renamed(part, to);
        }
    }

    fn rig(&self) -> Option<&Rig> {
        self.trial.rig()
    }

    /// The names of the joints, if there is a figure.
    fn joints(&self) -> Vec<String> {
        let names = self.rig().map(|rig| rig.joint_names().map(str::to_owned));
        names.into_iter().flatten().collect()
    }

    /// A joint: from a list if there is a figure, else as it is typed.
    fn joint(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        now: &str,
        set: impl FnOnce(&mut GraphDef, String),
    ) {
        let joints = self.joints();
        if joints.is_empty() {
            let mut names = [now.to_owned()];
            let edit = rows.whole_text(name, &mut names);
            let [to] = names;
            self.document.apply(name, edit, |graph| {
                set(graph, to);
                Ok(())
            });
        } else {
            self.document
                .named(rows, name, &joints, None, Some(now), |graph, to| {
                    if let Some(to) = to {
                        set(graph, to);
                    }
                });
        }
    }
}

fn numbers(graph: &GraphDef) -> Vec<String> {
    let float = |p: &&ParameterDef| matches!(p.kind, ParameterKind::Float { .. });
    let all = graph.parameters.iter().filter(float);
    all.map(|parameter| parameter.name.clone()).collect()
}

fn names<T>(list: &[T], name: impl Fn(&T) -> &String) -> Vec<String> {
    list.iter().map(|part| name(part).clone()).collect()
}

/// Changes the transition `index` of a machine.
fn transition(
    graph: &mut GraphDef,
    machine: &str,
    index: usize,
    change: impl FnOnce(&mut TransitionDef),
) {
    let machine = graph.machine_mut(machine);
    if let Some(found) = machine.and_then(|machine| machine.transitions.get_mut(index)) {
        change(found);
    }
}

fn at<T>(list: &mut [T], index: usize, change: impl FnOnce(&mut T)) {
    if let Some(found) = list.get_mut(index) {
        change(found);
    }
}

pub fn show(ui: &mut Ui, work: &mut Work<'_>) {
    if let Some(problem) = &work.document.problem {
        ui.label(RichText::new(problem).color(Palette::of(ui).error));
    }
    let chosen = work.chosen.clone();
    let graph = work.document.now().clone();
    let machine = graph.machine(work.machine);
    ScrollArea::vertical()
        .id_salt("graph properties")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            PropertyGrid::new("Properties").show(ui, |rows| match &chosen {
                Chosen::Graph => whole(rows, work, &graph),
                Chosen::States(names) => {
                    let mut states = machine.into_iter().flat_map(|m| &m.states);
                    match (names.len(), names.first()) {
                        (1, Some(name)) => {
                            let found = states.find(|state| state.name == *name);
                            if let Some((machine, found)) = machine.zip(found) {
                                state(rows, work, &graph, machine, found);
                            }
                        }
                        (many, _) => note(rows, &format!("{many} states are selected")),
                    }
                }
                Chosen::Transition(index) => {
                    if let Some(machine) = machine
                        && let Some(found) = machine.transitions.get(*index)
                    {
                        one_transition(rows, work, &graph, machine, (*index, found));
                    }
                }
                Chosen::Parameter(name) => {
                    let mut all = graph.parameters.iter().enumerate();
                    if let Some((index, found)) = all.find(|(_, p)| p.name == *name) {
                        parameter(rows, work, index, found);
                    }
                }
                Chosen::Clip(name) => clip::show(rows, work, &graph, name),
                Chosen::BlendSpace(name) => space::show(rows, work, &graph, name),
                Chosen::Search(name) => search::show(rows, work, &graph, name),
                Chosen::Machine(name) => {
                    if let Some(found) = graph.machine(name) {
                        one_machine(rows, work, found);
                    }
                }
                Chosen::Layer(name) => {
                    let mut all = graph.layers.iter().enumerate();
                    if let Some((index, found)) = all.find(|(_, layer)| layer.name == *name) {
                        layer(rows, work, &graph, index, found);
                    }
                }
            });
        });
}

/// Whether a joint sounds like a foot.
fn is_foot(joint: &str) -> bool {
    let name = joint.to_lowercase();
    name.contains("foot") || name.contains("ankle")
}

/// That clips move the figure, by its first joint, which is usually the one.
fn moves_figure(joints: &[String]) -> Option<RootMotionDef> {
    Some(RootMotionDef {
        joint: joints.first()?.clone(),
        rotation: true,
        vertical: false,
    })
}

/// Hair, capes and tails.
fn dangles(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, graph: &GraphDef) {
    type Part = fn(&mut DangleDef) -> &mut f64;
    let usual = DangleDef::new("");
    let numbers: [(&str, NumberSpec, f64, Part); 5] = [
        (
            "Swings per second",
            plain().range(0.0, 60.0),
            usual.hertz,
            |strand| &mut strand.hertz,
        ),
        (
            "Damping",
            plain().range(0.0, 10.0),
            usual.damping,
            |strand| &mut strand.damping,
        ),
        (
            "Gravity",
            plain().range(0.0, 10.0),
            usual.gravity,
            |strand| &mut strand.gravity,
        ),
        ("Air", plain().range(0.0, 100.0), usual.air, |strand| {
            &mut strand.air
        }),
        (
            "Radius",
            NumberSpec::length().range(0.0, 10.0),
            usual.radius,
            |strand| &mut strand.radius,
        ),
    ];
    for (index, strand) in graph.dangle.iter().enumerate() {
        let title = format!("Strand {}", index + 1);
        let gone = rows.removable_section(&title, |rows| {
            work.joint(rows, "Joint", &strand.joint, |graph, to| {
                at(&mut graph.dangle, index, |strand| strand.joint = to);
            });
            for (name, spec, usual, part) in numbers {
                let now = *part(&mut strand.clone());
                work.document
                    .number(rows, name, spec, Some(usual), now, |graph, to| {
                        at(&mut graph.dangle, index, |strand| *part(strand) = to);
                    });
            }
        });
        if gone {
            work.document.edit("Remove Strand", |graph| {
                graph.dangle.remove(index);
                Ok(())
            });
        }
    }
    if add(rows, "Add Strand") {
        const LOOSE: [&str; 12] = [
            "cape", "cloak", "hair", "pony", "braid", "tail", "skirt", "scarf", "cloth", "strap",
            "chain", "antenna",
        ];
        let joints = work.joints();
        let taken = |joint: &&String| !graph.dangle.iter().any(|d| d.joint == **joint);
        let loose = |joint: &&String| {
            let name = joint.to_lowercase();
            LOOSE.iter().any(|word| name.contains(word))
        };
        let mut free = joints.iter().filter(taken);
        // Everything below a joint swings with it, so an outer one is the safer guess.
        let last = free.clone().next_back();
        let joint = free.find(loose).or(last).cloned().unwrap_or_default();
        work.document.edit("Add Strand", |graph| {
            graph.dangle.push(DangleDef::new(&joint));
            Ok(())
        });
    }
}

/// What the graph says about the figure.
fn whole(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, graph: &GraphDef) {
    rows.section("Movement", |rows| {
        let moves = graph.root_motion.as_ref();
        let joints = work.joints();
        // The first joint is usually the one.
        let first = joints.first().cloned().unwrap_or_default();
        work.document
            .toggle(rows, "Clips move it", moves.is_some(), |graph, on| {
                graph.root_motion = on.then_some(RootMotionDef {
                    joint: first,
                    rotation: true,
                    vertical: false,
                });
            });
        if let Some(moves) = moves {
            fn change(graph: &mut GraphDef, change: impl FnOnce(&mut RootMotionDef)) {
                graph.root_motion.as_mut().map(change);
            }
            work.joint(rows, "Moving joint", &moves.joint, |graph, to| {
                change(graph, |moves| moves.joint = to);
            });
            work.document
                .toggle(rows, "Turn it too", moves.rotation, |graph, on| {
                    change(graph, |moves| moves.rotation = on);
                });
            work.document
                .toggle(rows, "Up and down too", moves.vertical, |graph, on| {
                    change(graph, |moves| moves.vertical = on);
                });
        }
    });
    rows.section("Feet on the ground", |rows| {
        for (index, foot) in graph.feet.iter().enumerate() {
            let title = format!("Foot {}", index + 1);
            let gone = rows.removable_section(&title, |rows| {
                work.joint(rows, "Joint", &foot.joint, |graph, to| {
                    at(&mut graph.feet, index, |foot| foot.joint = to);
                });
                let spec = NumberSpec::length().range(0.0, 10.0);
                work.document
                    .number(rows, "Reach", spec, Some(0.4), foot.reach, |graph, to| {
                        at(&mut graph.feet, index, |foot| foot.reach = to);
                    });
            });
            if gone {
                work.document.edit("Remove Foot", |graph| {
                    graph.feet.remove(index);
                    Ok(())
                });
            }
        }
        if add(rows, "Add Foot") {
            let joints = work.joints();
            let taken = |joint: &&String| !graph.feet.iter().any(|foot| foot.joint == **joint);
            let free = || joints.iter().filter(taken);
            let joint = free()
                .find(|joint| is_foot(joint))
                .or_else(|| free().next())
                .cloned();
            work.document.edit("Add Foot", |graph| {
                graph.feet.push(FootDef {
                    joint: joint.unwrap_or_default(),
                    reach: 0.4,
                });
                Ok(())
            });
        }
    });
    rows.section("What swings by itself", |rows| dangles(rows, work, graph));
    let mirrors = graph.clips.iter().any(|clip| clip.mirror)
        || graph.searches.iter().any(|search| search.mirrored);
    if mirrors || !graph.sides.is_empty() {
        rows.section("Left and right", |rows| sides(rows, work, graph));
    }
    if graph.clips.iter().any(|clip| clip.file.is_some()) || !graph.joints.is_empty() {
        rows.section("Joints of clips from other files", |rows| {
            note(rows, "Only names that differ need a line here.");
            for (theirs, own) in &graph.joints {
                let title = theirs.clone();
                let gone = rows.removable_section(&title, |rows| {
                    let mut names = [theirs.clone()];
                    let edit = rows.whole_text("There", &mut names);
                    let [to] = names;
                    work.document.apply("Rename Joint", edit, |graph| {
                        if graph.joints.contains_key(&to) || to.trim().is_empty() {
                            let why = format!("there is a line for \"{to}\" already");
                            return Err(AnimError::InvalidInput(why));
                        }
                        if let Some(own) = graph.joints.remove(theirs) {
                            graph.joints.insert(to, own);
                        }
                        Ok(())
                    });
                    work.joint(rows, "Here", own, |graph, to| {
                        graph.joints.insert(theirs.clone(), to);
                    });
                });
                if gone {
                    work.document.edit("Remove Joint", |graph| {
                        graph.joints.remove(theirs);
                        Ok(())
                    });
                }
            }
            if add(rows, "Add Joint") {
                let own = work.joints().into_iter().next().unwrap_or_default();
                let mut name = "joint".to_owned();
                while graph.joints.contains_key(&name) {
                    name.push('_');
                }
                work.document.edit("Add Joint", |graph| {
                    graph.joints.insert(name, own);
                    Ok(())
                });
            }
        });
    }
}

/// Joints whose names do not tell which is left and which is right.
fn sides(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, graph: &GraphDef) {
    note(rows, "Names like hand_l and hand_r need no line here.");
    for (index, (one, other)) in graph.sides.iter().enumerate() {
        let title = format!("Pair {}", index + 1);
        let gone = rows.removable_section(&title, |rows| {
            let set = |graph: &mut GraphDef, to: String| {
                if to != *one && (graph.sides.contains_key(&to) || to.trim().is_empty()) {
                    let why = format!("there is a pair with \"{to}\" already");
                    return Err(AnimError::InvalidInput(why));
                }
                if let Some(other) = graph.sides.remove(one) {
                    graph.sides.insert(to, other);
                }
                Ok(())
            };
            let joints = work.joints();
            if joints.is_empty() {
                work.document.whole_text(rows, "One side", one, set);
            } else {
                let at = joints.iter().position(|joint| joint == one);
                let options: Vec<&str> = joints.iter().map(String::as_str).collect();
                work.document
                    .choice(rows, "One side", &options, at, |graph, to| {
                        set(graph, joints[to].clone())
                    });
            }
            work.joint(rows, "Other side", other, |graph, to| {
                graph.sides.insert(one.clone(), to);
            });
        });
        if gone {
            work.document.edit("Remove Pair", |graph| {
                graph.sides.remove(one);
                Ok(())
            });
        }
    }
    if add(rows, "Add Pair") {
        let joints = work.joints();
        let known = |joint: &&String| {
            let mut pairs = graph.sides.iter();
            !pairs.any(|(one, other)| one == *joint || other == *joint)
        };
        // With itself, which means that it has no other side. That is right until one is chosen.
        let joint = joints.iter().find(known).cloned().unwrap_or_default();
        work.document.edit("Add Pair", |graph| {
            graph.sides.insert(joint.clone(), joint);
            Ok(())
        });
    }
}

fn state(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    graph: &GraphDef,
    machine: &MachineDef,
    state: &StateDef,
) {
    let own = state.name.clone();
    rows.section("State", |rows| {
        let part = Part::State {
            machine: &machine.name,
            name: &own,
        };
        let clips = names(&graph.clips, |clip| &clip.name);
        let spaces = names(&graph.blend_spaces, |space| &space.name);
        let machines: Vec<String> = names(&graph.machines, |machine| &machine.name)
            .into_iter()
            .filter(|name| *name != machine.name)
            .collect();
        let (kind, now) = match &state.motion {
            MotionDef::Clip(name) => (0, name),
            MotionDef::BlendSpace(name) => (1, name),
            MotionDef::Machine(name) => (2, name),
            MotionDef::Search(name) => (3, name),
        };
        let searches = names(&graph.searches, |search| &search.name);
        let lists = [&clips, &spaces, &machines, &searches];
        let make = [
            MotionDef::Clip,
            MotionDef::BlendSpace,
            MotionDef::Machine,
            MotionDef::Search,
        ];
        let missing = [
            "there is no clip yet",
            "there is no blend space yet",
            "there is no other machine yet",
            "there is no search yet",
        ];
        let place = (graph.machines.iter())
            .position(|m| m.name == machine.name)
            .zip(machine.states.iter().position(|s| s.name == own));
        let set = |graph: &mut GraphDef, motion: MotionDef| {
            if let Some((machine, state)) = place {
                graph.machines[machine].states[state].motion = motion;
            }
        };
        let kinds = ["Clip", "Blend space", "Machine", "Search"];
        work.document
            .choice(rows, "Plays a", &kinds, Some(kind), |graph, kind| {
                let first = lists[kind].first();
                let first = first.ok_or_else(|| AnimError::InvalidInput(missing[kind].into()))?;
                set(graph, make[kind](first.clone()));
                Ok(())
            });
        work.document
            .named(rows, "Which", lists[kind], None, Some(now), |graph, to| {
                if let Some(to) = to {
                    set(graph, make[kind](to));
                }
            });
        let spec = plain().range(0.0, 100.0);
        work.document
            .number(rows, "Speed", spec, Some(1.0), state.speed, |graph, to| {
                if let Some((machine, state)) = place {
                    graph.machines[machine].states[state].speed = to;
                }
            });
        let follows = state.speed_param.as_deref();
        let all = numbers(graph);
        work.document.named(
            rows,
            "Speed times",
            &all,
            Some(NONE),
            follows,
            |graph, to| {
                if let Some((machine, state)) = place {
                    graph.machines[machine].states[state].speed_param = to;
                }
            },
        );
        // Last, because the name is not the same after it.
        work.name(rows, part);
    });
    rows.section("Goes on to", |rows| {
        for (index, transition) in machine.transitions.iter().enumerate() {
            let from = transition.from.as_deref();
            if from.is_some_and(|from| from != state.name) {
                continue;
            }
            let any = if from.is_none() { " (from any)" } else { "" };
            let text = format!("{}{any}: {}", transition.to, reason(transition));
            let text = shortened(&text, 44);
            if rows.ui().add(Button::new(&text)).clicked() {
                *work.chosen = Chosen::Transition(index);
            }
        }
        let others = names(&machine.states, |state| &state.name);
        let mut picked = [0];
        let options: Vec<&str> = std::iter::once("Choose a state")
            .chain(others.iter().map(String::as_str))
            .collect();
        let edit = rows.choice("Add one to", &mut picked, &options, None);
        if edit.committed
            && let Some(to) = picked[0].checked_sub(1)
        {
            let (document, chosen) = (&mut *work.document, &mut *work.chosen);
            add_transition(document, work.machine, &own, &others[to], chosen);
        }
    });
}

fn one_transition(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    graph: &GraphDef,
    machine: &MachineDef,
    (index, now): (usize, &TransitionDef),
) {
    let own = machine.name.as_str();
    let states = names(&machine.states, |state| &state.name);
    rows.section("Transition", |rows| {
        let from = now.from.as_deref();
        work.document.named(
            rows,
            "From",
            &states,
            Some("Any state"),
            from,
            |graph, to| {
                transition(graph, own, index, |t| {
                    if to.is_none() {
                        // Only one state has a clip to wait for.
                        t.exit_time = None;
                    }
                    t.from = to;
                });
            },
        );
        work.document
            .named(rows, "To", &states, None, Some(&now.to), |graph, to| {
                transition(graph, own, index, |t| t.to = to.unwrap_or_default());
            });
    });
    rows.section("Happens when", |rows| {
        for (number, test) in now.when.iter().enumerate() {
            let title = format!("Condition {}", number + 1);
            let gone = rows.removable_section(&title, |rows| {
                condition(rows, work, graph, own, (index, number), test);
            });
            if gone {
                work.document.edit("Remove Condition", |graph| {
                    transition(graph, own, index, |t| {
                        t.when.remove(number);
                    });
                    Ok(())
                });
            }
        }
        if graph.parameters.is_empty() {
            note(rows, "Conditions test parameters, and there are none yet.");
        } else if add(rows, "Add Condition") {
            let first = &graph.parameters[0];
            let test = ConditionDef {
                param: first.name.clone(),
                op: words::tests(first.kind)[0].0,
                value: 0.0,
            };
            work.document.edit("Add Condition", |graph| {
                transition(graph, own, index, |t| {
                    // It took the place of a reason, and now there is one.
                    if t.when.is_empty() && t.exit_time == Some(1.0) {
                        t.exit_time = None;
                    }
                    t.when.push(test);
                });
                Ok(())
            });
        }
        let waits = now.exit_time;
        if now.from.is_some() {
            work.document
                .toggle(rows, "Wait for the clip", waits.is_some(), |graph, on| {
                    transition(graph, own, index, |t| t.exit_time = on.then_some(1.0));
                });
        }
        if let Some(phase) = waits {
            work.document
                .number(rows, "Until", share(), Some(1.0), phase, |graph, to| {
                    transition(graph, own, index, |t| t.exit_time = Some(to));
                });
        }
        let first = NumberSpec::whole();
        let priority = now.priority as f64;
        work.document
            .number(rows, "Order", first, Some(0.0), priority, |graph, to| {
                transition(graph, own, index, |t| t.priority = to.round() as i64);
            });
    });
    rows.section("Blend", |rows| {
        let (spec, length) = (seconds(), now.duration);
        work.document
            .number(rows, "Seconds", spec, Some(0.2), length, |graph, to| {
                transition(graph, own, index, |t| t.duration = to);
            });
        let kinds = ["Cross-fade", "Keep the momentum"];
        let kind = usize::from(now.blend == TransitionBlend::Inertial);
        work.document
            .choice(rows, "Kind", &kinds, Some(kind), |graph, kind| {
                let blend = [TransitionBlend::CrossFade, TransitionBlend::Inertial][kind];
                transition(graph, own, index, |t| t.blend = blend);
                Ok(())
            });
        if now.blend == TransitionBlend::CrossFade {
            ease(rows, work, own, index, now.ease);
        }
        let toggle = now.interruptible;
        work.document
            .toggle(rows, "Others may cut in", toggle, |graph, on| {
                transition(graph, own, index, |t| t.interruptible = on);
            });
        work.document
            .toggle(rows, "Keep in step", now.sync, |graph, on| {
                transition(graph, own, index, |t| t.sync = on);
            });
    });
}

fn condition(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    graph: &GraphDef,
    machine: &str,
    (index, number): (usize, usize),
    test: &ConditionDef,
) {
    let change = |graph: &mut GraphDef, change: &mut dyn FnMut(&mut ConditionDef)| {
        transition(graph, machine, index, |t| at(&mut t.when, number, change));
    };
    let all = names(&graph.parameters, |parameter| &parameter.name);
    let kinds: Vec<ParameterKind> = graph.parameters.iter().map(|p| p.kind).collect();
    let now = Some(test.param.as_str());
    work.document
        .named(rows, "Parameter", &all, None, now, |graph, to| {
            let Some(to) = to else { return };
            let kind = all.iter().position(|name| *name == to).map(|at| kinds[at]);
            change(graph, &mut |test| {
                test.param.clone_from(&to);
                let fits = kind.map_or(&[][..], words::tests);
                if !fits.iter().any(|(op, _)| *op == test.op)
                    && let Some((first, _)) = fits.first()
                {
                    test.op = *first;
                }
            });
        });
    let kind = graph.parameters.iter().find(|p| p.name == test.param);
    let tests = kind.map_or(&[][..], |parameter| words::tests(parameter.kind));
    if tests.len() > 1 {
        let options: Vec<&str> = tests.iter().map(|(_, name)| *name).collect();
        let now = tests.iter().position(|(op, _)| *op == test.op);
        work.document
            .choice(rows, "Test", &options, now, |graph, to| {
                change(graph, &mut |test| test.op = tests[to].0);
                Ok(())
            });
    }
    let compares = !matches!(
        test.op,
        CompareOp::IsTrue | CompareOp::IsFalse | CompareOp::Triggered
    );
    if compares {
        work.document
            .number(rows, "Value", plain(), None, test.value, |graph, to| {
                change(graph, &mut |test| test.value = to);
            });
    }
}

fn ease(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, own: &str, index: usize, now: EaseDef) {
    let mut options: Vec<&str> = words::EASES.iter().map(|(_, name)| *name).collect();
    options.push("Own curve");
    let at = words::EASES.iter().position(|(ease, _)| *ease == now);
    let at = at.unwrap_or(words::EASES.len());
    work.document
        .choice(rows, "Curve", &options, Some(at), |graph, to| {
            let named = words::EASES.get(to).map(|(ease, _)| *ease);
            let ease = named.unwrap_or(EaseDef::Bezier([0.25, 0.1, 0.25, 1.0]));
            transition(graph, own, index, |t| t.ease = ease);
            Ok(())
        });
    if let EaseDef::Bezier([x1, y1, x2, y2]) = now {
        let spec = plain().range(0.0, 1.0);
        for (name, first, point) in [
            ("Start handle", true, [x1, y1]),
            ("End handle", false, [x2, y2]),
        ] {
            let mut values = [point];
            let edit = rows.vector(name, &mut values, spec, None);
            let [[x, y]] = values;
            work.document.apply(name, edit, |graph| {
                transition(graph, own, index, |t| {
                    t.ease = EaseDef::Bezier(if first {
                        [x, y, x2, y2]
                    } else {
                        [x1, y1, x, y]
                    });
                });
                Ok(())
            });
        }
    }
}

fn parameter(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, index: usize, now: &ParameterDef) {
    fn set(graph: &mut GraphDef, index: usize, kind: ParameterKind) {
        at(&mut graph.parameters, index, |p| p.kind = kind);
    }
    rows.section("Parameter", |rows| {
        let kinds = ["Number", "Switch", "Trigger"];
        let kind = match now.kind {
            ParameterKind::Float { .. } => 0,
            ParameterKind::Bool { .. } => 1,
            ParameterKind::Trigger => 2,
        };
        work.document
            .choice(rows, "Kind", &kinds, Some(kind), |graph, to| {
                let new = match to {
                    0 => ParameterKind::Float {
                        default: 0.0,
                        smoothing_hz: None,
                    },
                    1 => ParameterKind::Bool { default: false },
                    _ => ParameterKind::Trigger,
                };
                set(graph, index, new);
                Ok(())
            });
        match now.kind {
            ParameterKind::Float {
                default,
                smoothing_hz,
            } => {
                work.document
                    .number(rows, "At first", plain(), None, default, |graph, to| {
                        let kind = ParameterKind::Float {
                            default: to,
                            smoothing_hz,
                        };
                        set(graph, index, kind);
                    });
                let smooth = smoothing_hz.is_some();
                work.document
                    .toggle(rows, "Follow softly", smooth, |graph, on| {
                        let kind = ParameterKind::Float {
                            default,
                            smoothing_hz: on.then_some(3.0),
                        };
                        set(graph, index, kind);
                    });
                if let Some(speed) = smoothing_hz {
                    let spec = plain().range(0.01, 1000.0);
                    work.document.number(
                        rows,
                        "How quickly",
                        spec,
                        Some(3.0),
                        speed,
                        |graph, to| {
                            let kind = ParameterKind::Float {
                                default,
                                smoothing_hz: Some(to),
                            };
                            set(graph, index, kind);
                        },
                    );
                }
            }
            ParameterKind::Bool { default } => {
                work.document
                    .toggle(rows, "On at first", default, |graph, on| {
                        set(graph, index, ParameterKind::Bool { default: on });
                    });
            }
            ParameterKind::Trigger => {
                note(rows, "Stays set until a transition that tests it is taken.");
            }
        }
        work.name(rows, Part::Parameter(&now.name));
    });
}

fn one_machine(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, now: &MachineDef) {
    rows.section("Machine", |rows| {
        let states = names(&now.states, |state| &state.name);
        let first = Some(now.entry.as_str());
        work.document
            .named(rows, "Begins with", &states, None, first, |graph, to| {
                if let Some(machine) = graph.machine_mut(&now.name) {
                    machine.entry = to.unwrap_or_default();
                }
            });
        work.name(rows, Part::Machine(&now.name));
    });
}

fn layer(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    graph: &GraphDef,
    index: usize,
    now: &LayerDef,
) {
    fn change(graph: &mut GraphDef, index: usize, change: impl FnOnce(&mut LayerDef)) {
        at(&mut graph.layers, index, change);
    }
    rows.section("Layer", |rows| {
        let machines = names(&graph.machines, |machine| &machine.name);
        let machine = Some(now.machine.as_str());
        work.document
            .named(rows, "Machine", &machines, None, machine, |graph, to| {
                change(graph, index, |layer| layer.machine = to.unwrap_or_default());
            });
        if index > 0 {
            let modes = [
                LayerMode::Override,
                LayerMode::Additive(AdditiveReference::RestPose),
                LayerMode::Additive(AdditiveReference::ClipStart),
            ];
            let options = [
                "Replaces what is below",
                "Adds to it, from the rest pose",
                "Adds to it, from the clip's start",
            ];
            let mode = modes.iter().position(|mode| *mode == now.mode);
            work.document
                .choice(rows, "Effect", &options, mode, |graph, to| {
                    change(graph, index, |layer| layer.mode = modes[to]);
                    Ok(())
                });
        }
        work.document.number(
            rows,
            "Weight",
            share(),
            Some(1.0),
            now.weight,
            |graph, to| {
                change(graph, index, |layer| layer.weight = to);
            },
        );
        let follows = now.weight_param.as_deref();
        let all = numbers(graph);
        work.document.named(
            rows,
            "Weight times",
            &all,
            Some(NONE),
            follows,
            |graph, to| {
                change(graph, index, |layer| layer.weight_param = to);
            },
        );
        let ui = rows.ui();
        let (up, down) = ui
            .horizontal(|ui| {
                let button = |ui: &mut Ui, name, icon, on| {
                    ui.add_enabled(on, Button::new(name).icon(icon)).clicked()
                };
                let last = index + 1 < graph.layers.len();
                (
                    button(ui, "Earlier", Icon::ChevronUp, index > 0),
                    button(ui, "Later", Icon::ChevronDown, last),
                )
            })
            .inner;
        if up || down {
            work.document.edit("Move Layer", |graph| {
                graph
                    .layers
                    .swap(index, if up { index - 1 } else { index + 1 });
                Ok(())
            });
        }
        work.name(rows, Part::Layer(&now.name));
    });
    rows.section("Only these joints", |rows| {
        if now.mask.is_empty() {
            note(rows, "All of them.");
        }
        for (number, mask) in now.mask.iter().enumerate() {
            let title = format!("Joint {}", number + 1);
            fn set(
                graph: &mut GraphDef,
                (index, number): (usize, usize),
                set: impl FnOnce(&mut MaskDef),
            ) {
                change(graph, index, |layer| at(&mut layer.mask, number, set));
            }
            let here = (index, number);
            let gone = rows.removable_section(&title, |rows| {
                work.joint(rows, "Joint", &mask.joint, |graph, to| {
                    set(graph, here, |mask| mask.joint = to);
                });
                work.document.number(
                    rows,
                    "Share",
                    share(),
                    Some(1.0),
                    mask.weight,
                    |graph, to| {
                        set(graph, here, |mask| mask.weight = to);
                    },
                );
                work.document
                    .toggle(rows, "And all below it", mask.descendants, |graph, on| {
                        set(graph, here, |mask| mask.descendants = on);
                    });
            });
            if gone {
                work.document.edit("Remove Joint", |graph| {
                    change(graph, index, |layer| {
                        layer.mask.remove(number);
                    });
                    Ok(())
                });
            }
        }
        if add(rows, "Add Joint") {
            let joint = work.joints().into_iter().next().unwrap_or_default();
            work.document.edit("Add Joint", |graph| {
                change(graph, index, |layer| {
                    layer.mask.push(MaskDef {
                        joint,
                        weight: 1.0,
                        descendants: true,
                    });
                });
                Ok(())
            });
        }
    });
}
