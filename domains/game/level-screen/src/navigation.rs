//! Navigation in the 3D view: the walkable surfaces, links and volumes, coloured by area type,
//! and the handle at the far end of a link.

use std::time::Duration;

use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::{LevelEditor, Viewport};
use game_editor::session::{NavShown, Session, SurfaceView};
use studio_ui::egui::epaint::Mesh;
use studio_ui::egui::{Painter, Shape as Drawn};
use studio_ui::{Align2, Color32, Palette, Pos2, Rect, Stroke, Ui, theme, vec2};
use viewport_tools::View;

/// Surfaces nearer to the camera than this are cut off.
const NEAR: f64 = 0.05;
/// How often to look whether the surfaces are built.
const LOOK: Duration = Duration::from_millis(30);
/// Ordinary ground, the other area types in turn, and where nobody can walk.
const GROUND: Color32 = Color32::from_rgb(60, 150, 255);
const OTHERS: [Color32; 6] = [
    Color32::from_rgb(255, 170, 40),
    Color32::from_rgb(170, 100, 255),
    Color32::from_rgb(90, 210, 110),
    Color32::from_rgb(255, 110, 180),
    Color32::from_rgb(240, 225, 70),
    Color32::from_rgb(50, 215, 215),
];
const BLOCKED: Color32 = Color32::from_rgb(235, 70, 60);

fn color_of(area: u8) -> Color32 {
    match area {
        0 => GROUND,
        more => OTHERS[usize::from(more - 1) % OTHERS.len()],
    }
}

/// The surfaces over the view, while they are asked for.
#[derive(Default)]
pub struct Overlay {
    pub on: bool,
    surfaces: SurfaceView,
}

impl Overlay {
    /// Keep the surfaces up to date around `near`. It never waits for them.
    pub fn update(&mut self, ui: &Ui, session: &Session, near: DVec3) {
        if !self.on {
            return;
        }
        let near = Vec3::new(near.x as f32, near.y as f32, near.z as f32);
        self.surfaces
            .update(session, size_of(&session.editor), near);
        if self.surfaces.pending() {
            ui.ctx().request_repaint_after(LOOK);
        }
    }

    /// What shows now, and whether it is older than the level.
    pub fn shown(&self) -> Option<(&NavShown, bool)> {
        let shown = self.surfaces.shown().filter(|_| self.on)?;
        Some((shown, self.surfaces.pending()))
    }

    /// Forget everything, for another level.
    pub fn reset(&mut self) {
        self.surfaces.reset();
    }

    pub fn paint(&self, painter: &Painter, rect: Rect, view: &View, editor: &LevelEditor) {
        if !self.on {
            return;
        }
        let shown = self.surfaces.shown();
        let screen = |at: DVec3| {
            let at = view.project(at)?;
            Some(rect.min + vec2(at[0] as f32, at[1] as f32))
        };
        if let Some(shown) = shown {
            surfaces(painter, view, &screen, shown);
        }
        // Links and volumes in the colour of their area.
        let number = |name: &str| {
            let areas = shown.map(|shown| &shown.areas[..]).unwrap_or_default();
            areas.iter().find(|(_, n)| n == name).map_or(0, |&(n, _)| n)
        };
        for shape in editor.navigation_shapes() {
            let color = shape
                .area
                .as_deref()
                .map_or(BLOCKED, |name| color_of(number(name)));
            for [a, b] in shape.lines {
                line(painter, rect, view, a, b, Stroke::new(1.5, color));
            }
        }
        // The ends of a link that touch no surface.
        for &(start, end, connected) in shown.iter().flat_map(|shown| &shown.drawing.links) {
            if connected {
                continue;
            }
            for at in [start, end].into_iter().filter_map(|at| screen(at.into())) {
                for side in [vec2(5.0, 5.0), vec2(5.0, -5.0)] {
                    painter.line_segment([at - side, at + side], Stroke::new(2.0, BLOCKED));
                }
            }
        }
        self.legend(painter, rect);
    }

    /// What the colours mean, in the corner of the view.
    fn legend(&self, painter: &Painter, rect: Rect) {
        let Some(shown) = self.surfaces.shown() else {
            text(painter, rect.min + vec2(10.0, 8.0), "Navigation: building…");
            return;
        };
        let mut at = rect.min + vec2(10.0, 8.0);
        let mut title = "Navigation".to_owned();
        if let Some(size) = &shown.size {
            title = format!("Navigation of {size}");
        }
        if self.surfaces.pending() {
            title.push_str(": building…");
        }
        let none = !shown.walkable;
        if none {
            title = "This level has no navigation".to_owned();
        }
        text(painter, at, &title);
        let mut row = |color: Color32, name: &str| {
            at.y += 18.0;
            let swatch = Rect::from_min_size(at + vec2(0.0, 2.0), vec2(11.0, 11.0));
            painter.rect_filled(swatch, 2.0, color);
            text(painter, at + vec2(17.0, 0.0), name);
        };
        if !none {
            let mut areas = shown.areas.clone();
            areas.sort_unstable();
            for (area, name) in &areas {
                row(color_of(*area), name);
            }
            row(BLOCKED, "blocked");
        }
        if let Some(problem) = &shown.problem {
            text(painter, at + vec2(0.0, 18.0), problem);
        }
    }
}

/// White letters with a dark shade, readable on any picture.
pub(crate) fn text(painter: &Painter, at: Pos2, words: &str) {
    for (shift, color) in [(1.0, Color32::from_black_alpha(200)), (0.0, Color32::WHITE)] {
        let at = at + vec2(shift, shift);
        painter.text(at, Align2::LEFT_TOP, words, theme::body(), color);
    }
}

fn surfaces(
    painter: &Painter,
    view: &View,
    screen: &impl Fn(DVec3) -> Option<Pos2>,
    shown: &NavShown,
) {
    let mut mesh = Mesh::default();
    for (corners, area) in &shown.drawing.triangles {
        let color = color_of(*area).gamma_multiply(0.38);
        let first = mesh.vertices.len() as u32;
        let cut = in_front(view, &corners.map(DVec3::from));
        for at in cut.into_iter().filter_map(screen) {
            mesh.colored_vertex(at, color);
        }
        for next in first + 2..mesh.vertices.len() as u32 {
            mesh.add_triangle(first, next - 1, next);
        }
    }
    painter.add(Drawn::mesh(mesh));
    let edge = Stroke::new(1.0, Color32::from_black_alpha(150));
    for &[a, b] in &shown.edges {
        if let Some(ends) = view.project_line(a.into(), b.into()) {
            let ends = ends.map(|at| painter.clip_rect().min + vec2(at[0] as f32, at[1] as f32));
            painter.line_segment(ends, edge);
        }
    }
}

/// The part of a triangle that lies before the camera.
fn in_front(view: &View, corners: &[DVec3; 3]) -> Vec<DVec3> {
    let depth = |at: DVec3| (at - view.eye()).dot(view.forward()) - NEAR;
    let mut part = Vec::with_capacity(4);
    for i in 0..3 {
        let (from, to) = (corners[i], corners[(i + 1) % 3]);
        let (a, b) = (depth(from), depth(to));
        if a >= 0.0 {
            part.push(from);
        }
        if (a > 0.0 && b < 0.0) || (a < 0.0 && b > 0.0) {
            part.push(from.lerp(to, a / (a - b)));
        }
    }
    part
}

fn line(painter: &Painter, rect: Rect, view: &View, a: DVec3, b: DVec3, stroke: Stroke) {
    if let Some(ends) = view.project_line(a, b) {
        let ends = ends.map(|at| rect.min + vec2(at[0] as f32, at[1] as f32));
        painter.line_segment(ends, stroke);
    }
}

/// The size of walker that shows: that of a selected walker, or else the first.
fn size_of(editor: &LevelEditor) -> usize {
    let sizes = &editor.level().world.navigation;
    let chosen = editor.selection().iter();
    let mut walkers = chosen.filter_map(|&id| editor.walker(id));
    let name = walkers.next().and_then(|walker| walker.size.as_ref());
    name.and_then(|name| {
        sizes
            .iter()
            .position(|size| size.name.as_ref() == Some(name))
    })
    .unwrap_or(0)
}

/// The square at the far end of the selected link, to take hold of it.
pub fn end_handle(
    ui: &Ui,
    painter: &Painter,
    rect: Rect,
    viewport: &Viewport,
    editor: &LevelEditor,
) {
    let Some((at, held)) = viewport.link_end_mark(editor) else {
        return;
    };
    let p = Palette::of(ui);
    let at = rect.min + vec2(at[0] as f32, at[1] as f32);
    let place = Rect::from_center_size(at, vec2(11.0, 11.0));
    let fill = if held { p.warning } else { p.selection };
    painter.rect_filled(place, 2.0, fill);
    let edge = Stroke::new(1.0, Color32::from_black_alpha(160));
    painter.rect_stroke(place, 2.0, edge, studio_ui::egui::StrokeKind::Outside);
}
