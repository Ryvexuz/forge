//! A clip: where it comes from, and what is marked in it.

use animation_core::graph_def::{ClipDef, GraphDef, NamedTime};
use animation_core::graph_edit::Part;
use asset_db::catalog::resolve_uri;
use live_link::level_document::AssetKind;
use studio_ui::controls::property::{AssetSpec, Rows};
use studio_ui::egui::{StrokeKind, WidgetInfo};
use studio_ui::{
    Align2, CursorIcon, Icon, Palette, Rect, Sense, Stroke, Ui, accesskit, pos2, theme, vec2,
};

use super::{Work, add, at, note, seconds};
use crate::figure::Trial;

mod warps;

/// Which of the two lists of a clip.
#[derive(Clone, Copy, PartialEq)]
enum Marks {
    Events,
    Steps,
}

impl Marks {
    fn list(self, clip: &ClipDef) -> &Vec<NamedTime> {
        match self {
            Self::Events => &clip.events,
            Self::Steps => &clip.sync_markers,
        }
    }

    fn list_mut(self, clip: &mut ClipDef) -> &mut Vec<NamedTime> {
        match self {
            Self::Events => &mut clip.events,
            Self::Steps => &mut clip.sync_markers,
        }
    }
}

fn change(graph: &mut GraphDef, name: &str, change: impl FnOnce(&mut ClipDef)) {
    if let Some(clip) = graph.clips.iter_mut().find(|clip| clip.name == name) {
        change(clip);
    }
}

/// How `file` is written in a graph in `folder`, such as `../moves/run.glb`.
fn from_folder(folder: &str, file: &str) -> String {
    let split = |path: &str| -> Vec<String> {
        let parts = path.split('/').filter(|part| !part.is_empty());
        parts.map(str::to_owned).collect()
    };
    let (folder, file) = (split(folder), split(file));
    let same = folder.iter().zip(&file).take_while(|(a, b)| a == b).count();
    let up = std::iter::repeat_n("..", folder.len() - same);
    let down = file[same..].iter().map(String::as_str);
    let parts: Vec<&str> = up.chain(down).collect();
    parts.join("/")
}

pub fn show(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, graph: &GraphDef, name: &str) {
    let Some(clip) = graph.clips.iter().find(|clip| clip.name == name) else {
        return;
    };
    let length = work.rig().and_then(|rig| rig.clip_length(name));
    rows.section("Clip", |rows| {
        source(rows, work, clip);
        work.document
            .toggle(rows, "Repeats", clip.looping, |graph, on| {
                change(graph, name, |clip| clip.looping = on);
            });
        work.document.toggle(
            rows,
            "Left and right exchanged",
            clip.mirror,
            |graph, on| {
                change(graph, name, |clip| clip.mirror = on);
            },
        );
        if let Some(length) = length {
            note(rows, &format!("{length:.2} seconds long"));
        }
        work.name(rows, Part::Clip(name));
    });
    if work.document.now().clips.iter().all(|c| c.name != name) {
        // It has another name since a moment ago.
        return;
    }
    rows.section("Events", |rows| {
        note(rows, "Scripts hear of these in on_event.");
        marks(rows, work, clip, Marks::Events, length);
    });
    rows.section("Steps", |rows| {
        note(rows, "Clips with the same steps are blended step by step.");
        marks(rows, work, clip, Marks::Steps, length);
    });
    rows.section("Stretches that end where a script says", |rows| {
        warps::show(rows, work, graph, clip, length);
    });
}

/// The file and the clip in it.
fn source(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, clip: &ClipDef) {
    let name = clip.name.as_str();
    let path = work.document.path().to_owned();
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    let now = clip.file.as_ref();
    let mut files = [now.and_then(|file| resolve_uri(folder, file))];
    let available: Vec<&str> = work.models.iter().map(String::as_str).collect();
    let spec = AssetSpec {
        kind: AssetKind::Model.as_str(),
        icon: Icon::Mesh,
        available: &available,
    };
    let edit = rows.asset("From another file", &mut files, spec);
    let [file] = files;
    if edit.any() {
        work.document.apply("Clip File", edit, |graph| {
            change(graph, name, |clip| {
                clip.file = file.map(|file| from_folder(folder, &file));
            });
            Ok(())
        });
    }
    // The names in the figure's own file are known.
    let own = work.trial.model().and_then(|model| model.rig.as_ref());
    let known = own
        .filter(|_| clip.file.is_none())
        .map(|rig| rig.clip_names());
    let there = clip.clip.as_deref().unwrap_or(name);
    let set = |graph: &mut GraphDef, to: String| {
        change(graph, name, |clip| {
            clip.clip = (to != clip.name).then_some(to);
        });
    };
    if let Some(known) = known {
        work.document.named(
            rows,
            "In the file",
            &known,
            None,
            Some(there),
            |graph, to| {
                if let Some(to) = to {
                    set(graph, to);
                }
            },
        );
    } else {
        let mut names = [there.to_owned()];
        let edit = rows.whole_text("In the file", &mut names);
        let [to] = names;
        work.document.apply("Clip in the File", edit, |graph| {
            set(graph, to);
            Ok(())
        });
    }
}

fn marks(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    clip: &ClipDef,
    which: Marks,
    length: Option<f64>,
) {
    let name = clip.name.as_str();
    let list = which.list(clip);
    if let Some(length) = length.filter(|length| *length > 0.0) {
        strip(rows.ui(), work, clip, which, length);
    }
    for (index, mark) in list.iter().enumerate() {
        let kind = match which {
            Marks::Events => "Event",
            Marks::Steps => "Step",
        };
        let title = format!("{kind} {}", index + 1);
        let gone = rows.removable_section(&title, |rows| {
            let mut names = [mark.name.clone()];
            let edit = rows.whole_text("Name", &mut names);
            let [to] = names;
            work.document.apply("Rename", edit, |graph| {
                change(graph, name, |clip| {
                    at(which.list_mut(clip), index, |mark| mark.name = to);
                });
                Ok(())
            });
            let spec = seconds().range(0.0, length.unwrap_or(1e4));
            work.document
                .number(rows, "At second", spec, None, mark.time, |graph, to| {
                    change(graph, name, |clip| {
                        at(which.list_mut(clip), index, |mark| mark.time = to);
                    });
                });
        });
        if gone {
            work.document.edit("Remove", |graph| {
                change(graph, name, |clip| {
                    which.list_mut(clip).remove(index);
                });
                Ok(())
            });
        }
    }
    let (text, new) = match which {
        Marks::Events => ("Add Event", "event"),
        Marks::Steps => ("Add Step", "step"),
    };
    if add(rows, text) {
        put(work, name, which, new, 0.0);
    }
}

fn put(work: &mut Work<'_>, clip: &str, which: Marks, name: &str, time: f64) {
    work.document.edit("Add", |graph| {
        change(graph, clip, |clip| {
            which.list_mut(clip).push(NamedTime {
                name: name.to_owned(),
                time,
            });
        });
        Ok(())
    });
}

/// The time of the clip from left to right, with its marks to drag. A double
/// click adds one.
fn strip(ui: &mut Ui, work: &mut Work<'_>, clip: &ClipDef, which: Marks, length: f64) {
    let p = Palette::of(ui);
    let width = ui.available_width() - 12.0;
    let (area, back) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
    let area = area.shrink2(vec2(6.0, 2.0));
    let title = match which {
        Marks::Events => "Events in the clip",
        Marks::Steps => "Steps in the clip",
    };
    back.widget_info(|| WidgetInfo::labeled(accesskit::Role::Group, true, title));
    let x_of = |time: f64| area.left() + area.width() * (time / length) as f32;
    let time_at = |x: f32| {
        let share = f64::from((x - area.left()) / area.width()).clamp(0.0, 1.0);
        (share * length * 1000.0).round() / 1000.0
    };
    let bar = Rect::from_min_max(pos2(area.left(), area.top() + 12.0), area.max);
    ui.painter().rect_filled(bar, 2.0, p.field);
    let line = Stroke::new(1.0, p.border);
    ui.painter().rect_stroke(bar, 2.0, line, StrokeKind::Inside);
    if let Some(now) = playing(work.trial, &clip.name) {
        let x = x_of(now);
        let line = Stroke::new(1.0, p.success);
        ui.painter().vline(x, bar.y_range(), line);
    }
    let mut on_mark = false;
    for (index, mark) in which.list(clip).iter().enumerate() {
        let x = x_of(mark.time);
        let grip = Rect::from_min_max(pos2(x - 5.0, bar.top()), pos2(x + 5.0, bar.bottom()));
        let id = ui.scope_id().with((title, index));
        let response = ui.interact(grip, id, Sense::drag());
        let response = response.on_hover_and_drag_cursor(CursorIcon::ResizeHorizontal);
        let label = format!("{} at {} s", mark.name, mark.time);
        response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Slider, true, &label));
        on_mark |= response.hovered();
        let edit = studio_ui::Edit {
            began: response.drag_started(),
            live: response.dragged(),
            committed: response.drag_stopped(),
            cancelled: false,
        };
        let to = response.interact_pointer_pos().map(|at| time_at(at.x));
        work.document.apply("Move Mark", edit, |graph| {
            change(graph, &clip.name, |clip| {
                at(which.list_mut(clip), index, |mark| {
                    mark.time = to.unwrap_or(mark.time);
                });
            });
            Ok(())
        });
        let color = if response.hovered() || response.dragged() {
            p.accent
        } else {
            p.text
        };
        ui.painter()
            .vline(x, bar.y_range(), Stroke::new(2.0, color));
        let at = pos2(x, area.top());
        let font = theme::small();
        ui.painter()
            .text(at, Align2::CENTER_TOP, &mark.name, font, color);
    }
    if back.double_clicked()
        && !on_mark
        && let Some(at) = back.interact_pointer_pos()
    {
        let new = if which == Marks::Events {
            "event"
        } else {
            "step"
        };
        put(work, &clip.name, which, new, time_at(at.x));
    }
}

/// How many seconds into a clip a state is that plays it right now.
fn playing(trial: &Trial, clip: &str) -> Option<f64> {
    let graph = trial.tried_graph()?;
    let mut all = graph.machines.iter().filter_map(|m| trial.playing(&m.name));
    all.find(|(name, _)| *name == clip).map(|(_, time)| time)
}
