//! A blend space: clips at places of a line or a plane.

use animation_core::graph_def::{BlendSampleDef, BlendSpaceDef, GraphDef, ParameterKind};
use animation_core::graph_edit::Part;
use game_script::GraphValue;
use studio_ui::controls::property::Rows;
use studio_ui::egui::{StrokeKind, WidgetInfo};
use studio_ui::{
    Align2, CursorIcon, Edit, Palette, Rect, Sense, Stroke, Ui, accesskit, pos2, theme, vec2,
};

use super::{NONE, Work, add, at, names, note, numbers, plain};
use crate::range;

fn change(graph: &mut GraphDef, name: &str, change: impl FnOnce(&mut BlendSpaceDef)) {
    if let Some(space) = graph.blend_spaces.iter_mut().find(|s| s.name == name) {
        change(space);
    }
}

pub fn show(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, graph: &GraphDef, name: &str) {
    let Some(space) = graph.blend_spaces.iter().find(|space| space.name == name) else {
        return;
    };
    let all = numbers(graph);
    rows.section("Blend space", |rows| {
        let across = space.axes.first().map(String::as_str);
        work.document
            .named(rows, "Across", &all, None, across, |graph, to| {
                change(graph, name, |space| {
                    if let Some((first, to)) = space.axes.first_mut().zip(to) {
                        *first = to;
                    }
                });
            });
        let up = space.axes.get(1).map(String::as_str);
        work.document
            .named(rows, "Up", &all, Some(NONE), up, |graph, to| {
                change(graph, name, |space| {
                    space.axes.truncate(1);
                    space.axes.extend(to);
                    let sides = space.axes.len();
                    for sample in &mut space.samples {
                        sample.at.resize(sides, 0.0);
                    }
                });
            });
        map(rows.ui(), work, graph, space);
        work.name(rows, Part::BlendSpace(name));
    });
    let clips = names(&graph.clips, |clip| &clip.name);
    rows.section("Clips in it", |rows| {
        for (index, sample) in space.samples.iter().enumerate() {
            let title = format!("Clip {}", index + 1);
            let gone = rows.removable_section(&title, |rows| {
                let clip = Some(sample.clip.as_str());
                work.document
                    .named(rows, "Clip", &clips, None, clip, |graph, to| {
                        change(graph, name, |space| {
                            at(&mut space.samples, index, |sample| {
                                sample.clip = to.unwrap_or_default();
                            });
                        });
                    });
                for (axis, value) in sample.at.iter().enumerate() {
                    let label = space.axes.get(axis).map_or("", String::as_str);
                    work.document
                        .number(rows, label, plain(), None, *value, |graph, to| {
                            change(graph, name, |space| {
                                at(&mut space.samples, index, |sample| sample.at[axis] = to);
                            });
                        });
                }
            });
            if gone {
                work.document.edit("Remove Clip", |graph| {
                    change(graph, name, |space| {
                        space.samples.remove(index);
                    });
                    Ok(())
                });
            }
        }
        if clips.is_empty() {
            note(rows, "The graph has no clips yet.");
        } else if add(rows, "Add Clip to Blend") {
            let used = |clip: &&String| space.samples.iter().any(|s| s.clip == **clip);
            let clip = clips.iter().find(|clip| !used(clip)).unwrap_or(&clips[0]);
            // Beside the last one, because two in one place cannot be.
            let last = space.samples.iter().map(|s| s.at[0]);
            let next = last.fold(f64::NEG_INFINITY, f64::max) + 1.0;
            let mut place = vec![0.0; space.axes.len()];
            place[0] = if next.is_finite() { next } else { 0.0 };
            let sample = BlendSampleDef {
                clip: clip.clone(),
                at: place,
            };
            work.document.edit("Add Clip", |graph| {
                change(graph, name, |space| space.samples.push(sample));
                Ok(())
            });
        }
    });
}

/// The clips where they are, to drag, and the place that is played now, which
/// can be dragged too.
fn map(ui: &mut Ui, work: &mut Work<'_>, graph: &GraphDef, space: &BlendSpaceDef) {
    let flat = space.axes.len() < 2;
    let width = ui.available_width() - 12.0;
    let height = if flat { 56.0 } else { width.min(220.0) };
    let (area, back) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    let title = format!("Map of {}", space.name);
    back.widget_info(|| WidgetInfo::labeled(accesskit::Role::Canvas, true, &title));
    let p = Palette::of(ui);
    let painter = ui.painter().with_clip_rect(area);
    painter.rect_filled(area, 3.0, p.field);
    let line = Stroke::new(1.0, p.border);
    painter.rect_stroke(area, 3.0, line, StrokeKind::Inside);
    let inner = area.shrink2(vec2(22.0, 18.0));

    // The scale stays as it was while something is dragged.
    let id = back.id.with("scale");
    let scale: Vec<[f64; 2]> = space.axes.iter().map(|axis| range(graph, axis)).collect();
    let dragging = ui.input(|input| input.pointer.any_down());
    let kept: Option<Vec<[f64; 2]>> = ui.data(|data| data.get_temp(id));
    let scale = match kept.filter(|kept| dragging && kept.len() == scale.len()) {
        Some(kept) => kept,
        None => {
            ui.data_mut(|data| data.insert_temp(id, scale.clone()));
            scale
        }
    };
    let Some(&[left, right]) = scale.first() else {
        return;
    };
    let share = |value: f64, [low, high]: [f64; 2]| ((value - low) / (high - low)) as f32;
    let spot = |at: &[f64]| {
        let x = inner.left() + inner.width() * share(at[0], [left, right]);
        let up = scale
            .get(1)
            .zip(at.get(1))
            .map(|(scale, y)| share(*y, *scale));
        pos2(
            x,
            up.map_or(inner.center().y, |up| inner.bottom() - inner.height() * up),
        )
    };
    let value_at = |at: studio_ui::Pos2| -> Vec<f64> {
        let along = |share: f32, [low, high]: [f64; 2]| {
            let value = low + (high - low) * f64::from(share.clamp(0.0, 1.0));
            // As fine as the picture is.
            let step = 10f64.powf(((high - low) / 200.0).log10().ceil());
            (value / step).round() * step
        };
        let x = along((at.x - inner.left()) / inner.width(), [left, right]);
        let up = scale
            .get(1)
            .map(|s| along((inner.bottom() - at.y) / inner.height(), *s));
        std::iter::once(x).chain(up).collect()
    };
    if flat {
        painter.hline(inner.x_range(), inner.center().y, line);
    } else {
        painter.rect_stroke(inner, 0.0, line, StrokeKind::Inside);
    }
    let small = theme::small;
    let foot = area.bottom() - 2.0;
    let number = |value: f64| format!("{}", (value * 100.0).round() / 100.0);
    let weak = p.text_weak;
    let (start, end) = (pos2(inner.left(), foot), pos2(inner.right(), foot));
    painter.text(start, Align2::CENTER_BOTTOM, number(left), small(), weak);
    painter.text(end, Align2::CENTER_BOTTOM, number(right), small(), weak);
    let middle = pos2(inner.center().x, foot);
    painter.text(middle, Align2::CENTER_BOTTOM, &space.axes[0], small(), weak);
    if let Some(up) = space.axes.get(1) {
        let corner = area.left_top() + vec2(4.0, 2.0);
        painter.text(corner, Align2::LEFT_TOP, up, small(), weak);
    }

    // What is tried now.
    let kind = |axis: &String| graph.parameters.iter().find(|p| p.name == *axis);
    let now: Option<Vec<f64>> = (space.axes.iter())
        .map(|axis| {
            let kind = kind(axis).map(|p| p.kind)?;
            let ParameterKind::Float { .. } = kind else {
                return None;
            };
            match work.trial.value(axis, kind) {
                GraphValue::Number(value) => Some(value),
                _ => None,
            }
        })
        .collect();
    if (back.dragged() || back.clicked())
        && let Some(at) = back.interact_pointer_pos()
    {
        for (axis, value) in space.axes.iter().zip(value_at(at)) {
            work.trial.set(axis, GraphValue::Number(value));
        }
    }
    if let Some(now) = now {
        let at = spot(&now);
        let cross = Stroke::new(1.5, p.success);
        painter.vline(at.x, inner.y_range(), cross);
        if !flat {
            painter.hline(inner.x_range(), at.y, cross);
        }
    }

    for (index, sample) in space.samples.iter().enumerate() {
        if sample.at.len() != space.axes.len() {
            continue;
        }
        let at = spot(&sample.at);
        let grip = Rect::from_center_size(at, vec2(14.0, 14.0));
        let response = ui.interact(grip, back.id.with(index), Sense::drag());
        let response = response.on_hover_and_drag_cursor(CursorIcon::Move);
        let label = format!("{} in the map", sample.clip);
        response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Slider, true, &label));
        let edit = Edit {
            began: response.drag_started(),
            live: response.dragged(),
            committed: response.drag_stopped(),
            cancelled: false,
        };
        let to = response.interact_pointer_pos().map(value_at);
        work.document.apply("Move Clip", edit, |graph| {
            change(graph, &space.name, |space| {
                super::at(&mut space.samples, index, |sample| {
                    if let Some(to) = to {
                        sample.at = to;
                    }
                });
            });
            Ok(())
        });
        let hot = response.hovered() || response.dragged();
        let color = if hot { p.accent } else { p.text };
        painter.circle_filled(at, 4.5, color);
        let above = at - vec2(0.0, 6.0);
        painter.text(above, Align2::CENTER_BOTTOM, &sample.clip, small(), color);
    }
}
