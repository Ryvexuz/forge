//! The stretches of a clip whose end a script can put somewhere (motion warping).

use animation_core::graph_def::{ClipDef, GraphDef, WarpDef};
use studio_ui::controls::property::Rows;
use studio_ui::egui::{StrokeKind, WidgetInfo};
use studio_ui::{
    Align2, CursorIcon, Edit, Palette, Rect, Sense, Stroke, Ui, accesskit, pos2, theme, vec2,
};

use super::super::{Work, add, at, note, seconds};
use super::playing;

/// What of the figure arrives if no joint is chosen.
const FIGURE: &str = "The figure itself";
/// The shortest that a stretch gets by dragging, in seconds.
const LEAST: f64 = 0.02;

pub fn show(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    graph: &GraphDef,
    clip: &ClipDef,
    length: Option<f64>,
) {
    let name = clip.name.as_str();
    note(rows, "At its end the figure is where entity:warp says.");
    // By their places in the graph.
    let all = graph.warps.iter().enumerate();
    let own: Vec<(usize, &WarpDef)> = all.filter(|(_, warp)| warp.clip == name).collect();
    if let Some(length) = length.filter(|length| *length > 0.0 && !own.is_empty()) {
        strip(rows.ui(), work, name, &own, length);
    }
    for (number, (index, warp)) in own.iter().enumerate() {
        let index = *index;
        let title = format!("Stretch {}", number + 1);
        let gone = rows.removable_section(&title, |rows| {
            let mut names = [warp.name.clone()];
            let edit = rows.whole_text("Name", &mut names);
            let [to] = names;
            work.document.apply("Rename", edit, |graph| {
                at(&mut graph.warps, index, |warp| warp.name = to);
                Ok(())
            });
            type Time = fn(&mut WarpDef) -> &mut f64;
            let spec = seconds().range(0.0, length.unwrap_or(1e4));
            let times: [(&str, f64, Time); 2] = [
                ("From second", warp.from, |warp| &mut warp.from),
                ("To second", warp.to, |warp| &mut warp.to),
            ];
            for (title, now, time) in times {
                work.document
                    .number(rows, title, spec, None, now, |graph, to| {
                        at(&mut graph.warps, index, |warp| *time(warp) = to);
                    });
            }
            let mut joints = work.joints();
            // One of a figure that is not here now can still be seen.
            joints.extend(
                (warp.joint.iter())
                    .filter(|j| !joints.contains(j))
                    .cloned()
                    .collect::<Vec<_>>(),
            );
            let joint = warp.joint.as_deref();
            work.document.named(
                rows,
                "What arrives",
                &joints,
                Some(FIGURE),
                joint,
                |graph, to| {
                    at(&mut graph.warps, index, |warp| warp.joint = to);
                },
            );
        });
        if gone {
            work.document.edit("Remove Stretch", |graph| {
                graph.warps.remove(index);
                Ok(())
            });
        }
    }
    if clip.looping {
        note(rows, "A clip that repeats has no end to go to.");
    } else if graph.root_motion.is_none() {
        note(rows, "Clips have to move the figure for it, see Graph.");
    } else if let Some(place) = gap(&own, length.unwrap_or(1.0))
        && add(rows, "Add Stretch")
    {
        let [from, to] = place;
        let new = WarpDef {
            name: "place".to_owned(),
            clip: name.to_owned(),
            from,
            to,
            joint: None,
        };
        work.document.edit("Add Stretch", |graph| {
            graph.warps.push(new);
            Ok(())
        });
    }
}

/// The longest part of a clip in which there is no stretch yet.
fn gap(own: &[(usize, &WarpDef)], length: f64) -> Option<[f64; 2]> {
    let mut taken: Vec<[f64; 2]> = own.iter().map(|(_, warp)| [warp.from, warp.to]).collect();
    taken.sort_by(|a, b| a[0].total_cmp(&b[0]));
    taken.push([length, length]);
    let mut from = 0.0;
    let mut longest: Option<[f64; 2]> = None;
    for [start, end] in taken {
        if start - from >= LEAST && longest.is_none_or(|[a, b]| start - from > b - a) {
            longest = Some([from, start]);
        }
        from = end.max(from);
    }
    longest
}

/// The time of the clip from left to right, with stretches to drag as a whole and at both ends.
fn strip(ui: &mut Ui, work: &mut Work<'_>, clip: &str, own: &[(usize, &WarpDef)], length: f64) {
    let p = Palette::of(ui);
    let width = ui.available_width() - 12.0;
    let (area, back) = ui.allocate_exact_size(vec2(width, 34.0), Sense::hover());
    let title = "Stretches in the clip";
    back.widget_info(|| WidgetInfo::labeled(accesskit::Role::Group, true, title));
    let area = area.shrink2(vec2(6.0, 2.0));
    let bar = Rect::from_min_max(pos2(area.left(), area.top() + 12.0), area.max);
    ui.painter().rect_filled(bar, 2.0, p.field);
    let line = Stroke::new(1.0, p.border);
    ui.painter().rect_stroke(bar, 2.0, line, StrokeKind::Inside);
    let x_of = |time: f64| bar.left() + bar.width() * (time / length) as f32;
    let time_at = |x: f32| {
        let share = f64::from((x - bar.left()) / bar.width()).clamp(0.0, 1.0);
        (share * length * 1000.0).round() / 1000.0
    };
    for (index, warp) in own {
        let (index, from, to) = (*index, warp.from, warp.to);
        // It stops at its neighbours, because two cannot have the same moment.
        let others = own.iter().filter(|(other, _)| *other != index);
        let others: Vec<[f64; 2]> = others.map(|(_, o)| [o.from, o.to]).collect();
        let before = others.iter().filter(|[_, end]| *end <= from + 1e-9);
        let after = others.iter().filter(|[start, _]| *start >= to - 1e-9);
        let low = before.fold(0.0, |low, [_, end]| end.max(low));
        let high = after.fold(length, |high, [start, _]| start.min(high));
        let [left, right] = [from, to].map(x_of);
        let whole = Rect::from_x_y_ranges(left..=right, bar.y_range());
        let end = |x: f32| Rect::from_x_y_ranges(x - 4.0..=x + 4.0, bar.y_range());
        let mut hot = false;
        for (part, place, cursor, says) in [
            (
                "whole",
                whole,
                CursorIcon::Grab,
                format!("{} from {from} s to {to} s", warp.name),
            ),
            (
                "from",
                end(left),
                CursorIcon::ResizeHorizontal,
                format!("{} from {from} s", warp.name),
            ),
            (
                "to",
                end(right),
                CursorIcon::ResizeHorizontal,
                format!("{} to {to} s", warp.name),
            ),
        ] {
            let id = ui.scope_id().with((title, index, part));
            let response = ui.interact(place, id, Sense::drag());
            let response = response.on_hover_and_drag_cursor(cursor);
            response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Slider, true, &says));
            hot |= response.hovered() || response.dragged();
            let edit = Edit {
                began: response.drag_started(),
                live: response.dragged(),
                committed: response.drag_stopped(),
                cancelled: false,
            };
            // Where in the stretch it was taken.
            let grip: f64 = if response.drag_started() {
                let at = ui.input(|input| input.pointer.press_origin());
                let grip = at.map_or(0.0, |at| time_at(at.x) - from);
                ui.data_mut(|data| data.insert_temp(id, grip));
                grip
            } else {
                ui.data(|data| data.get_temp(id)).unwrap_or_default()
            };
            let time = response.interact_pointer_pos().map(|at| time_at(at.x));
            work.document.apply("Move Stretch", edit, |graph| {
                let Some(time) = time else { return Ok(()) };
                at(&mut graph.warps, index, |warp| match part {
                    "from" => warp.from = time.min(to - LEAST).max(low),
                    "to" => warp.to = time.max(from + LEAST).min(high),
                    _ => {
                        let long = to - from;
                        warp.from = (time - grip).min(high - long).max(low);
                        warp.to = warp.from + long;
                    }
                });
                Ok(())
            });
        }
        let color = if hot { p.accent } else { p.text };
        ui.painter()
            .rect_filled(whole, 2.0, color.gamma_multiply(0.35));
        for x in [left, right] {
            ui.painter()
                .vline(x, bar.y_range(), Stroke::new(2.0, color));
        }
        let at = pos2(whole.center().x, area.top());
        ui.painter()
            .text(at, Align2::CENTER_TOP, &warp.name, theme::small(), color);
    }
    if let Some(now) = playing(work.trial, clip) {
        let x = x_of(now);
        ui.painter()
            .vline(x, bar.y_range(), Stroke::new(1.0, p.success));
    }
}
