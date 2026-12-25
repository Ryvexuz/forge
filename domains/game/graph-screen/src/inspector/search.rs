//! A search: recordings in which the figure finds by itself what fits (motion matching).

use animation_core::graph_def::{GraphDef, ParameterDef, ParameterKind, SearchDef};
use animation_core::graph_edit::Part;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::Rows;

use super::{NONE, Work, add, at, is_foot, moves_figure, names, note, numbers, plain, seconds};

fn change(graph: &mut GraphDef, name: &str, change: impl FnOnce(&mut SearchDef)) {
    if let Some(search) = graph.searches.iter_mut().find(|s| s.name == name) {
        change(search);
    }
}

/// A search through all clips that works at once. What it needs is added to the graph: numbers for
/// the way, and that clips move the figure.
pub fn add_to(graph: &mut GraphDef, name: &str, joints: &[String]) {
    // The usual names, or those that another search has already.
    let velocity = match graph.searches.first() {
        Some(other) => other.velocity.clone(),
        None => ["x", "z"].map(|wanted| number(graph, wanted)),
    };
    if graph.root_motion.is_none() {
        graph.root_motion = moves_figure(joints);
    }
    let mut search = SearchDef::new(name, ["", ""]);
    search.velocity = velocity;
    search.clips = names(&graph.clips, |clip| &clip.name);
    search.joints = joints.iter().filter(|j| is_foot(j)).cloned().collect();
    graph.searches.push(search);
}

/// The number `wanted` of the graph, which is added if there is none.
fn number(graph: &mut GraphDef, wanted: &str) -> String {
    if numbers(graph).iter().any(|name| name == wanted) {
        return wanted.to_owned();
    }
    let name = graph.free_name(Part::Parameter(wanted));
    graph.parameters.push(ParameterDef {
        name: name.clone(),
        kind: ParameterKind::Float {
            default: 0.0,
            smoothing_hz: None,
        },
    });
    name
}

pub fn show(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, graph: &GraphDef, name: &str) {
    let Some(search) = graph.searches.iter().find(|search| search.name == name) else {
        return;
    };
    let all = numbers(graph);
    rows.section("Where it is to go", |rows| {
        note(rows, "Metres per second in the space of the figure.");
        for (axis, title) in ["Sideways", "Forwards"].into_iter().enumerate() {
            let now = Some(search.velocity[axis].as_str());
            work.document
                .named(rows, title, &all, None, now, |graph, to| {
                    change(graph, name, |search| {
                        search.velocity[axis] = to.unwrap_or_default();
                    });
                });
        }
        let turn = search.turn.as_deref();
        work.document.named(
            rows,
            "Degrees to turn",
            &all,
            Some(NONE),
            turn,
            |graph, to| {
                change(graph, name, |search| search.turn = to);
            },
        );
    });
    clips(rows, work, graph, search);
    joints(rows, work, search);
    rows.section("How it chooses", |rows| settings(rows, work, search));
    // Last, because the name is not the same after it.
    rows.section("Search", |rows| work.name(rows, Part::Search(name)));
}

fn clips(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, graph: &GraphDef, search: &SearchDef) {
    let name = search.name.as_str();
    rows.section("Looks through", |rows| {
        let all = names(&graph.clips, |clip| &clip.name);
        for clip in &all {
            let on = search.clips.contains(clip);
            work.document.toggle(rows, clip, on, |graph, on| {
                change(graph, name, |search| {
                    search.clips.retain(|other| other != clip);
                    if on {
                        search.clips.push(clip.clone());
                    }
                });
            });
        }
        if all.is_empty() {
            note(rows, "The graph has no clips yet.");
        }
        if all.iter().any(|clip| !search.clips.contains(clip)) && add(rows, "All Clips") {
            work.document.edit("All Clips", |graph| {
                change(graph, name, |search| search.clips = all);
                Ok(())
            });
        }
        work.document
            .toggle(rows, "Mirrored as well", search.mirrored, |graph, on| {
                change(graph, name, |search| search.mirrored = on);
            });
    });
}

fn joints(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, search: &SearchDef) {
    let name = search.name.as_str();
    rows.section("What has to fit", |rows| {
        if search.joints.is_empty() {
            note(rows, "Joints such as the feet, so that they do not jump.");
        }
        for (index, joint) in search.joints.iter().enumerate() {
            let title = format!("Joint {}", index + 1);
            let gone = rows.removable_section(&title, |rows| {
                work.joint(rows, "Joint", joint, |graph, to| {
                    change(graph, name, |search| {
                        at(&mut search.joints, index, |joint| *joint = to);
                    });
                });
            });
            if gone {
                work.document.edit("Remove Joint", |graph| {
                    change(graph, name, |search| {
                        search.joints.remove(index);
                    });
                    Ok(())
                });
            }
        }
        if add(rows, "Add Joint") {
            let joints = work.joints();
            let free = || joints.iter().filter(|joint| !search.joints.contains(joint));
            let joint = free().find(|joint| is_foot(joint)).or(free().next());
            let joint = joint.cloned().unwrap_or_default();
            work.document.edit("Add Joint", |graph| {
                change(graph, name, |search| search.joints.push(joint));
                Ok(())
            });
        }
    });
}

fn settings(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, search: &SearchDef) {
    type Value = fn(&mut SearchDef) -> &mut f64;
    let usual = SearchDef::new("", ["", ""]);
    let settings: [(&str, NumberSpec, Value); 5] = [
        ("Way against pose", plain().range(0.0, 100.0), |s| {
            &mut s.path
        }),
        ("Half way to a new speed", seconds(), |s| &mut s.half_life),
        ("Looks every", seconds(), |s| &mut s.every),
        ("Blend", seconds(), |s| &mut s.blend),
        ("Turns corrected by", plain().range(0.0, 3600.0), |s| {
            &mut s.steer
        }),
    ];
    for (title, spec, value) in settings {
        let [usual, now] = [&usual, search].map(|search| *value(&mut search.clone()));
        work.document
            .number(rows, title, spec, Some(usual), now, |graph, to| {
                change(graph, &search.name, |search| *value(search) = to);
            });
    }
}
