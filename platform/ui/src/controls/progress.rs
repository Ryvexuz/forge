//! Progress of work that takes a while.

use egui::accesskit::Role;
use egui::{Rect, Sense, Ui, WidgetInfo, pos2, vec2};

use super::button::Button;
use super::{elided, text_at, text_beside};
use crate::Icon;
use crate::theme::{Palette, body, size, small, space};

/// Shows a named progress bar with a line of detail. `fraction` is `None` while
/// nobody knows how long it takes. Returns `true` when Cancel was pressed;
/// without `cancellable` there is no such button.
pub fn progress(
    ui: &mut Ui,
    name: &str,
    detail: &str,
    fraction: Option<f32>,
    cancellable: bool,
) -> bool {
    let p = Palette::of(ui);
    let mut cancelled = false;
    let width = ui.available_width();
    let height = 34.0;
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let button = if cancellable {
        size::CONTROL + space::S
    } else {
        0.0
    };
    let right = rect.right() - button;

    let percent = fraction.map(|f| (f.clamp(0.0, 1.0) * 100.0).floor());
    response.widget_info(|| WidgetInfo::labeled(Role::ProgressIndicator, true, name));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(100.0);
        if let Some(percent) = percent {
            node.set_numeric_value(f64::from(percent));
        }
        if !detail.is_empty() {
            node.set_description(detail);
        }
    });

    let painter = ui.painter();
    let line = rect.top() + 9.0;
    let percent_text = percent.map(|v| format!("{v:.0}%")).unwrap_or_default();
    let percent_galley = painter.layout_no_wrap(percent_text, body(), p.text_weak);
    let text_right = right - percent_galley.size().x;
    text_at(painter, text_right, line, percent_galley);
    let title = elided(
        painter,
        name,
        body(),
        p.text,
        text_right - rect.left() - 8.0,
    );
    let detail_left = rect.left() + title.size().x + 8.0;
    let detail = elided(
        painter,
        detail,
        small(),
        p.text_weak,
        text_right - detail_left - 8.0,
    );
    text_beside(painter, detail_left, line, &title, detail);
    text_at(painter, rect.left(), line, title);

    let scale = ui.pixels_per_point();
    let top = ((rect.top() + 23.0) * scale).round() / scale;
    let bar = Rect::from_min_max(pos2(rect.left(), top), pos2(right, top + 4.0));
    painter.rect_filled(bar, 2.0, p.button);
    match fraction {
        Some(fraction) => {
            let end = bar.left() + bar.width() * fraction.clamp(0.0, 1.0);
            painter.rect_filled(bar.with_max_x(end), 2.0, p.accent);
        }
        None => {
            // A short piece that runs along the bar. Thirty times a second is
            // smooth enough for that.
            let t = (ui.input(|input| input.time) * 0.6).fract() as f32;
            let length = bar.width() * 0.25;
            let start = bar.left() - length + t * (bar.width() + length);
            let piece = Rect::from_min_max(
                pos2(start.max(bar.left()), bar.top()),
                pos2((start + length).min(bar.right()), bar.bottom()),
            );
            if piece.is_positive() {
                painter.rect_filled(piece, 2.0, p.accent);
            }
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(33));
        }
    }

    if cancellable {
        let at = Rect::from_min_size(
            pos2(
                rect.right() - size::CONTROL,
                rect.center().y - size::CONTROL / 2.0,
            ),
            vec2(size::CONTROL, size::CONTROL),
        );
        let cancel = format!("Cancel {name}");
        cancelled = ui
            .put(at, Button::icon_only(Icon::Close, &cancel))
            .clicked();
    }
    cancelled
}
