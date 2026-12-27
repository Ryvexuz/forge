//! Properties of paths: their points, the road on them, what stands along them, and what goes
//! along one.

use std::collections::BTreeSet;

use game_editor::level_edit::{Drawing, EditError, LevelEditor};
use live_link::level_document::{
    AssetKind, AtEnd, Bend, Body, Components, InRow, Lies, MAX_PATH_ROWS, Path, PathPoint, PathRow,
    RideTurn, Rides, Road, RoadSurface, Solid,
};
use studio_ui::controls::button::Button;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::Rows;
use studio_ui::{Edit, Icon, Ui};

use super::values::named;
use super::{Work, degrees, from_zero, keep, size, tidy};

/// Metres at the sides of a road in which the ground goes back to its own height.
const FADE: f32 = 4.0;
/// Metres between new things along a path.
const EVERY: f32 = 4.0;
/// Metres a second of something new that goes along a path.
const SPEED: f32 = 3.0;

/// A path of ten metres.
pub(super) fn new_path() -> Path {
    Path {
        points: vec![PathPoint::new([0.0; 3]), PathPoint::new([0.0, 0.0, -10.0])],
        ..Path::default()
    }
}

/// Lets objects go along the first path of the level.
pub(super) fn add_ride(editor: &mut LevelEditor) -> Result<(), EditError> {
    let ids: Vec<u64> = editor.selection().iter().copied().collect();
    let mut paths = editor.objects().filter(|&id| editor.path(id).is_some());
    let Some(path) = paths.find(|id| !ids.contains(id)) else {
        let why = "the level has no path to go along yet";
        return Err(EditError::Refused(why.to_owned()));
    };
    drop(paths);
    editor.change_components("Add Part", None, &ids, |_, parts| {
        parts.rides.get_or_insert_with(|| Rides::new(path, SPEED));
        // Physics must not push it off its way.
        if let Some(collider) = &mut parts.collider
            && matches!(collider.body, Body::Static | Body::Dynamic { .. })
        {
            collider.body = Body::Kinematic;
        }
    })
}

fn buttons<const N: usize>(rows: &mut Rows<'_, '_>, titles: [(&str, Icon, bool); N]) -> [bool; N] {
    let pressed = rows.row("", None, |ui: &mut Ui, _, _| {
        ui.horizontal_wrapped(|ui| {
            titles.map(|(title, icon, on)| {
                ui.add_enabled(on, Button::new(title).icon(icon)).clicked()
            })
        })
        .inner
    });
    pressed.map_or([false; N], |(pressed, _)| pressed)
}

pub(super) fn path(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    work.toggle(rows, "Closed", |c| Some(&mut c.path.as_mut()?.closed));
    work.number(rows, "Width", size(), None, |c| {
        Some(&mut c.path.as_mut()?.width)
    });
    if let &[id] = work.ids {
        points(rows, work, id);
    }
    if work
        .parts
        .iter()
        .any(|c| c.path.as_ref().is_some_and(|p| p.road.is_none()))
    {
        let [road] = buttons(rows, [("Add Road", Icon::Plus, true)]);
        if road {
            let ground = work.session.editor.level().terrain.is_some();
            let lies = if ground {
                Lies::Shape(FADE)
            } else {
                Lies::Free
            };
            work.apply("Add Road", Edit::INSTANT, |_, parts| {
                if let Some(path) = &mut parts.path {
                    path.road.get_or_insert_with(|| Road::new(lies));
                }
            });
        }
    }
    let room = |c: &Components| {
        c.path
            .as_ref()
            .is_some_and(|p| p.rows.len() < MAX_PATH_ROWS)
    };
    if work.all(room) {
        // Choosing one adds a row of it.
        work.file(
            rows,
            "Add model",
            AssetKind::Model,
            |_| None,
            |parts, asset| {
                if let (Some(path), Some(asset)) = (&mut parts.path, asset) {
                    path.rows.push(PathRow::new(InRow::Model(asset), EVERY));
                }
            },
        );
        let names: Vec<String> = work
            .session
            .editor
            .level()
            .prefabs
            .keys()
            .cloned()
            .collect();
        if !names.is_empty() {
            let mut options = vec!["None"];
            options.extend(names.iter().map(String::as_str));
            work.choice(
                rows,
                "Add prefab",
                &options,
                |_| 0,
                |parts, chosen| {
                    let name = chosen.checked_sub(1).and_then(|at| names.get(at));
                    if let (Some(path), Some(name)) = (&mut parts.path, name) {
                        path.rows
                            .push(PathRow::new(InRow::Prefab(name.clone()), EVERY));
                    }
                },
            );
        }
    }
}

/// The points of the only selected path. Those in hand are changed together.
fn points(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, id: u64) {
    let editor = &work.session.editor;
    let (Some(way), Some(path)) = (editor.way(id), editor.path(id)) else {
        return;
    };
    let (count, closed) = (path.points.len(), path.closed);
    let length = format!("{:.2} m, {count} points", way.length());
    rows.row("Length", None, |ui, _, _| ui.label(length));
    let ground = editor.level().terrain.is_some();
    let [on, around, down] = buttons(
        rows,
        [
            ("Draw On", Icon::Plus, !closed),
            ("Turn Around", Icon::Undo, true),
            ("Put on Ground", Icon::Curve, ground),
        ],
    );
    let held = work.viewport.held_points(editor);
    let held: BTreeSet<usize> = held.map(|(_, points)| points.clone()).unwrap_or_default();
    let held: BTreeSet<usize> = held.into_iter().filter(|&point| point < count).collect();
    let mut done = Ok(());
    if on {
        work.viewport.sculpt = None;
        work.viewport.drawing = Some(Drawing::onwards(id));
    }
    if around {
        done = work.session.editor.turn_path_around(id);
        work.viewport.hold_points(id, BTreeSet::new());
    }
    if down {
        let all = (0..count).collect();
        let chosen = if held.is_empty() { &all } else { &held };
        done = work.session.editor.drop_path_points(id, chosen);
    }
    let title = match held.first() {
        None => {
            rows.row("Point", None, |ui, _, _| ui.label("Click one in the view"));
            if let Err(error) = done {
                work.steps.problem = Some(error.to_string());
            }
            return;
        }
        Some(first) if held.len() == 1 => format!("{} of {count}", first + 1),
        Some(_) => format!("{} of {count} points", held.len()),
    };
    rows.row("Point", None, |ui, _, _| ui.label(title));
    let first = held.first().copied().unwrap_or(0);
    let Some(point) = work.parts[0]
        .path
        .as_ref()
        .and_then(|path| path.points.get(first))
    else {
        return;
    };
    let point = *point;
    let each = |parts: &mut Components, change: &mut dyn FnMut(&mut PathPoint)| {
        let points = parts.path.iter_mut().flat_map(|path| &mut path.points);
        let chosen = points.enumerate().filter(|(index, _)| held.contains(index));
        chosen.for_each(|(_, point)| change(point));
    };
    if held.len() == 1 {
        work.vector(rows, "Point at", NumberSpec::length(), None, |c| {
            Some(&mut c.path.as_mut()?.points.get_mut(first)?.at)
        });
    }
    let kind = match point.bend {
        Bend::Smooth => 0,
        Bend::Corner => 1,
        Bend::Handles { .. } => 2,
    };
    let mut after = [kind];
    let names = ["Smooth", "Corner", "By Handles"];
    let edit = rows.choice("Goes through", &mut after, &names, None);
    let (chosen, session) = (held.clone(), &mut *work.session);
    work.steps.apply(session, edit, |session, token| {
        let bend = match after[0] {
            0 => Bend::Smooth,
            1 => Bend::Corner,
            _ => Bend::Handles {
                before: [0.0; 3],
                after: [0.0; 3],
            },
        };
        session.editor.bend_path(id, &chosen, bend, Some(token))
    });
    if let (Bend::Handles { before, after }, 1) = (point.bend, held.len()) {
        for (name, value, last) in [
            ("Handle before", before, false),
            ("Handle after", after, true),
        ] {
            let old = [value.map(tidy)];
            let mut new = old;
            let edit = rows.vector(name, &mut new, NumberSpec::length(), None);
            work.apply(name, edit, |_, parts| {
                each(parts, &mut |point| {
                    if let Bend::Handles { before, after } = &mut point.bend {
                        keep(if last { after } else { before }, old[0], new[0]);
                    }
                });
            });
        }
    }
    let usual = work.parts[0].path.as_ref().map_or(1.0, |path| path.width);
    let mut own = [point.width.is_some()];
    let edit = rows.toggle("Own width", &mut own, None);
    work.apply("Point Width", edit, |_, parts| {
        each(parts, &mut |point| {
            point.width = own[0].then(|| point.width.unwrap_or(usual));
        });
    });
    if let Some(width) = point.width {
        let mut number = [tidy(width)];
        let edit = rows.number("Width here", &mut number, size(), None);
        work.apply("Point Width", edit, |_, parts| {
            each(parts, &mut |point| point.width = Some(number[0] as f32));
        });
    }
    let mut roll = [tidy(point.roll)];
    let edit = rows.number(
        "Leans right °",
        &mut roll,
        degrees(-360.0, 360.0),
        Some(0.0),
    );
    work.apply("Lean Path", edit, |_, parts| {
        each(parts, &mut |point| point.roll = roll[0] as f32);
    });
    let least = if closed { 3 } else { 2 };
    let left = count - held.len();
    let [remove] = buttons(rows, [("Remove Point", Icon::Trash, left >= least)]);
    if remove {
        let removed = work.viewport.remove_held_points(&mut work.session.editor);
        done = removed.map(|_| ());
    }
    if let Err(error) = done {
        work.steps.problem = Some(error.to_string());
    }
}

fn surface(c: &mut Components) -> Option<&mut RoadSurface> {
    c.path.as_mut()?.road.as_mut()?.surface.as_mut()
}

fn road_of(c: &Components) -> Option<&Road> {
    c.path.as_ref()?.road.as_ref()
}

pub(super) fn has_road(c: &Components) -> bool {
    road_of(c).is_some()
}

pub(super) fn take_road(c: &mut Components) {
    if let Some(path) = &mut c.path {
        path.road = None;
    }
}

pub(super) fn road(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    work.choice(
        rows,
        "Lies",
        &["On the Ground", "Shapes the Ground", "Free"],
        |c| match road_of(c).map(|road| road.lies) {
            Some(Lies::Follow) | None => 0,
            Some(Lies::Shape(_)) => 1,
            Some(Lies::Free) => 2,
        },
        |parts, chosen| {
            let Some(road) = parts.path.as_mut().and_then(|path| path.road.as_mut()) else {
                return;
            };
            road.lies = [Lies::Follow, Lies::Shape(FADE), Lies::Free][chosen];
            if road.lies == Lies::Free {
                // It leaves the ground alone, so it has to have something of its own.
                (road.wider, road.paint) = (0.0, None);
            }
            if road.lies != Lies::Shape(FADE) && road.paint.is_none() {
                road.surface.get_or_insert_default();
            }
        },
    );
    let length = || from_zero(NumberSpec::length());
    work.number(rows, "Slope beside it", length(), None, |c| {
        match &mut c.path.as_mut()?.road.as_mut()?.lies {
            Lies::Shape(fade) => Some(fade),
            _ => None,
        }
    });
    let free = |c: &Components| road_of(c).is_some_and(|road| road.lies == Lies::Free);
    if !work.parts.iter().any(free) {
        work.number(rows, "Ground wider by", length(), Some(0.0), |c| {
            Some(&mut c.path.as_mut()?.road.as_mut()?.wider)
        });
        let terrain = work.session.editor.level().terrain.as_ref();
        let layers = terrain.into_iter().flat_map(|terrain| &terrain.layers);
        let layers: Vec<String> = layers.map(|layer| layer.name.clone()).collect();
        if !layers.is_empty() {
            let mut options = vec!["None"];
            options.extend(layers.iter().map(String::as_str));
            work.choice(
                rows,
                "Paints the ground",
                &options,
                |c| {
                    let paint = road_of(c).and_then(|road| road.paint.as_ref());
                    let at = paint.and_then(|paint| layers.iter().position(|name| name == paint));
                    at.map_or(0, |at| at + 1)
                },
                |parts, chosen| {
                    let road = parts.path.as_mut().and_then(|path| path.road.as_mut());
                    if let Some(road) = road {
                        let layer = chosen.checked_sub(1).and_then(|at| layers.get(at));
                        road.paint = layer.cloned();
                    }
                },
            );
        }
    }
    let mut on: Vec<bool> = (work.parts.iter())
        .map(|c| road_of(c).is_some_and(|road| road.surface.is_some()))
        .collect();
    let edit = rows.toggle("Has a surface", &mut on, None);
    work.apply("Road Surface", edit, |at, parts| {
        if let Some(road) = parts.path.as_mut().and_then(|path| path.road.as_mut()) {
            let old = road.surface.take();
            road.surface = on[at].then(|| old.unwrap_or_default());
        }
    });
    if on.contains(&false) {
        return;
    }
    work.file(
        rows,
        "Picture",
        AssetKind::Texture,
        |c| road_of(c)?.surface.as_ref()?.texture.as_ref(),
        |parts, asset| {
            if let Some(surface) = surface(parts) {
                surface.texture = asset;
            }
        },
    );
    work.file(
        rows,
        "Normal map",
        AssetKind::Texture,
        |c| road_of(c)?.surface.as_ref()?.normal.as_ref(),
        |parts, asset| {
            if let Some(surface) = surface(parts) {
                surface.normal = asset;
            }
        },
    );
    work.file(
        rows,
        "Material",
        AssetKind::Material,
        |c| road_of(c)?.surface.as_ref()?.material.as_ref(),
        |parts, asset| {
            if let Some(surface) = surface(parts) {
                surface.material = asset;
            }
        },
    );
    // Zero is the whole width of the road.
    work.number(rows, "Picture across", length(), Some(0.0), |c| {
        Some(&mut surface(c)?.tile[0])
    });
    work.number(rows, "Picture along", size(), None, |c| {
        Some(&mut surface(c)?.tile[1])
    });
    work.color(rows, "Color", |c| Some(&mut surface(c)?.color));
    let share = || NumberSpec::percent().range(0.0, 1.0);
    work.number(rows, "Roughness", share(), None, |c| {
        Some(&mut surface(c)?.roughness)
    });
    work.number(rows, "Thickness", length(), None, |c| {
        Some(&mut surface(c)?.thick)
    });
    let grip = from_zero(NumberSpec::default()).speed(0.01);
    work.number(rows, "Friction", grip, None, |c| {
        Some(&mut surface(c)?.friction)
    });
}

pub(super) fn has_rows(c: &Components) -> bool {
    c.path.as_ref().is_some_and(|path| !path.rows.is_empty())
}

pub(super) fn take_rows(c: &mut Components) {
    if let Some(path) = &mut c.path {
        path.rows.clear();
    }
}

fn row(c: &mut Components, index: usize) -> Option<&mut PathRow> {
    c.path.as_mut()?.rows.get_mut(index)
}

pub(super) fn along(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let counts = work.values(|c| Some(c.path.as_ref()?.rows.len()));
    let count = counts.into_iter().min().unwrap_or(0);
    let mut gone = None;
    for index in 0..count {
        let what = work.parts[0]
            .path
            .as_ref()
            .map(|path| &path.rows[index].what);
        let title = match what {
            Some(InRow::Model(name) | InRow::Prefab(name)) => format!("{}: {name}", index + 1),
            None => continue,
        };
        if rows.removable_section(&title, |rows| one_row(rows, work, index)) {
            gone = Some(index);
        }
    }
    if let Some(index) = gone {
        work.apply("Remove Along Path", Edit::INSTANT, |_, parts| {
            if let Some(path) = &mut parts.path {
                path.rows.remove(index);
            }
        });
    }
}

fn one_row(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, index: usize) {
    let is_model = |c: &Components| {
        let row = c.path.as_ref().and_then(|path| path.rows.get(index));
        row.is_some_and(|row| matches!(row.what, InRow::Model(_)))
    };
    let models = work.all(is_model);
    if models {
        work.file(
            rows,
            "Model",
            AssetKind::Model,
            |c| match &c.path.as_ref()?.rows.get(index)?.what {
                InRow::Model(name) => Some(name),
                InRow::Prefab(_) => None,
            },
            |parts, asset| {
                if let (Some(row), Some(asset)) = (row(parts, index), asset) {
                    row.what = InRow::Model(asset);
                }
            },
        );
        work.file(
            rows,
            "Material",
            AssetKind::Material,
            |c| c.path.as_ref()?.rows.get(index)?.material.as_ref(),
            |parts, asset| {
                if let Some(row) = row(parts, index) {
                    row.material = asset;
                }
            },
        );
    }
    let length = NumberSpec::length;
    let apart = length().range(0.05, f64::INFINITY);
    work.number(rows, "One every", apart, None, |c| {
        Some(&mut row(c, index)?.every)
    });
    work.toggle(rows, "Fits the length", |c| Some(&mut row(c, index)?.fit));
    for (name, end) in [("Free at the start", 0), ("Free at the end", 1)] {
        work.number(rows, name, from_zero(length()), Some(0.0), |c| {
            Some(&mut row(c, index)?.gaps[end])
        });
    }
    work.number(rows, "To the right", length(), Some(0.0), |c| {
        Some(&mut row(c, index)?.side)
    });
    work.number(rows, "Up", length(), Some(0.0), |c| {
        Some(&mut row(c, index)?.up)
    });
    work.number(rows, "Turned °", degrees(-360.0, 360.0), Some(0.0), |c| {
        Some(&mut row(c, index)?.turn)
    });
    work.number(rows, "Size", size(), Some(1.0), |c| {
        Some(&mut row(c, index)?.size)
    });
    work.toggle(rows, "On the ground", |c| Some(&mut row(c, index)?.ground));
    work.toggle(rows, "Upright", |c| Some(&mut row(c, index)?.upright));
    if models {
        let of = |c: &Components| c.path.as_ref()?.rows.get(index).cloned();
        work.choice(
            rows,
            "Bends",
            &["No", "Along the Path"],
            |c| usize::from(of(c).is_some_and(|row| row.bend)),
            |parts, chosen| {
                if let Some(row) = row(parts, index) {
                    row.bend = chosen == 1;
                    if !row.bend && row.solid == Solid::Box {
                        row.solid = Solid::Exact;
                    }
                }
            },
        );
        let all = [
            ("As It Looks", Solid::Exact),
            ("Not at All", Solid::Not),
            ("As a Box", Solid::Box),
        ];
        // Only what bends can be a box.
        let bends = work.all(|c| of(c).is_some_and(|row| row.bend));
        let all = &all[..if bends { 3 } else { 2 }];
        let names: Vec<&str> = all.iter().map(|(name, _)| *name).collect();
        work.choice(
            rows,
            "Collides",
            &names,
            |c| {
                let solid = of(c).map(|row| row.solid);
                let known = all.iter().position(|(_, one)| Some(*one) == solid);
                known.unwrap_or(0)
            },
            |parts, chosen| {
                if let Some(row) = row(parts, index) {
                    row.solid = all[chosen].1;
                }
            },
        );
    }
}

pub(super) fn rides(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let editor = &work.session.editor;
    let known = work.values(|c| Some(c.rides.as_ref()?.path));
    let mut names: Vec<String> = (known.iter())
        .map(|&id| editor.name(id).unwrap_or("Nothing").to_owned())
        .collect();
    let edit = rows.whole_text("Along the path of", &mut names);
    if edit.any() {
        match named(editor, names.first().map_or("", |name| name.trim())) {
            Ok(path) => work.apply("Path", edit, |_, parts| {
                if let Some(rides) = &mut parts.rides {
                    rides.path = path;
                }
            }),
            Err(problem) => work.steps.problem = Some(problem),
        }
    }
    let speed = NumberSpec::default();
    work.number(rows, "Speed", speed, None, |c| {
        Some(&mut c.rides.as_mut()?.speed)
    });
    work.number(rows, "Starts at", NumberSpec::length(), Some(0.0), |c| {
        Some(&mut c.rides.as_mut()?.start)
    });
    work.choice(
        rows,
        "At the end it",
        &["Stops", "Begins Again", "Turns Back"],
        |c| match c.rides.as_ref().map(|rides| rides.end) {
            Some(AtEnd::Stop) | None => 0,
            Some(AtEnd::Again) => 1,
            Some(AtEnd::Back) => 2,
        },
        |parts, chosen| {
            if let Some(rides) = &mut parts.rides {
                rides.end = [AtEnd::Stop, AtEnd::Again, AtEnd::Back][chosen];
            }
        },
    );
    work.text(
        rows,
        "Stays near tag",
        |c| {
            let near = c.rides.as_ref().and_then(|rides| rides.near.clone());
            near.unwrap_or_default()
        },
        |parts, tag| {
            if let Some(rides) = &mut parts.rides {
                rides.near = (!tag.is_empty()).then(|| tag.to_owned());
                if rides.near.is_some() {
                    rides.end = AtEnd::Stop;
                } else if rides.turns == RideTurn::Near {
                    rides.turns = RideTurn::No;
                }
            }
        },
    );
    let near = work.all(|c| c.rides.as_ref().is_some_and(|rides| rides.near.is_some()));
    let turns = ["Not at All", "Along the Path", "To What It Is Near"];
    work.choice(
        rows,
        "Turns",
        if near { &turns } else { &turns[..2] },
        |c| match c.rides.as_ref().map(|rides| rides.turns) {
            Some(RideTurn::No) | None => 0,
            Some(RideTurn::Along) => 1,
            Some(RideTurn::Near) => 2,
        },
        |parts, chosen| {
            if let Some(rides) = &mut parts.rides {
                rides.turns = [RideTurn::No, RideTurn::Along, RideTurn::Near][chosen];
            }
        },
    );
}
