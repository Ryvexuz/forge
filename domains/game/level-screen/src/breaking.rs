//! Where the selected object will break, as lines on its surface.

use std::sync::Arc;
use std::time::Duration;

use foundation::transform::Transform;
use foundation::vec::DVec3;
use game_editor::session::Session;
use game_runtime::world::{CutPreview, Cuts};
use studio_ui::egui::Painter;
use studio_ui::{Color32, Rect, Stroke, Ui, vec2};
use viewport_tools::View;

use crate::navigation::text;

/// How often to look whether the cuts are found.
const LOOK: Duration = Duration::from_millis(30);
const FIRST: Color32 = Color32::from_rgb(255, 120, 40);
const FINER: Color32 = Color32::from_rgb(255, 205, 120);

pub struct Overlay {
    pub on: bool,
    cuts: CutPreview,
    /// Where the object is that they are of.
    at: Transform,
}

impl Default for Overlay {
    fn default() -> Self {
        Self {
            on: true,
            cuts: CutPreview::default(),
            at: Transform::IDENTITY,
        }
    }
}

impl Overlay {
    /// Follow the selection. It never waits for the cuts.
    pub fn update(&mut self, ui: &Ui, session: &Session) {
        let editor = &session.editor;
        let mut chosen = editor.selection().iter();
        let one = chosen.next().filter(|_| self.on && chosen.next().is_none());
        let parts = one.and_then(|&id| Some((id, editor.components(id)?)));
        let of = parts.as_ref().and_then(|(id, parts)| {
            let model = session.model(&parts.model.as_ref()?.asset)?;
            self.at = editor.stands(*id);
            Some((&**parts, self.at.scale, model))
        });
        self.cuts.update(of);
        if self.cuts.pending() {
            ui.ctx().request_repaint_after(LOOK);
        }
    }

    /// The cuts of the selected object, or why it cannot break. Nothing while they are sought,
    /// or if it is not meant to.
    pub fn shown(&self) -> Option<&Result<Arc<Cuts>, String>> {
        self.cuts.shown().filter(|_| !self.cuts.pending())
    }

    pub fn paint(&self, painter: &Painter, rect: Rect, view: &View) {
        let corner = rect.left_bottom() + vec2(10.0, -24.0);
        let cuts = match self.cuts.shown() {
            Some(Ok(cuts)) => cuts,
            Some(Err(problem)) => return text(painter, corner, problem),
            None if self.cuts.pending() => return text(painter, corner, "Breaking: cutting…"),
            None => return,
        };
        text(
            painter,
            corner,
            &format!("Breaks into {} pieces", cuts.pieces),
        );
        let place = |p| -> DVec3 { (self.at.translation + self.at.rotation.rotate_vec(p)).into() };
        // The first cuts lie over the finer ones.
        for first in [false, true] {
            let stroke = match first {
                true => Stroke::new(1.6, FIRST),
                false => Stroke::new(1.0, FINER),
            };
            for line in cuts.lines.iter().filter(|line| line.first == first) {
                let [a, b] = line.ends.map(place);
                let normal: DVec3 = self.at.rotation.rotate_vec(line.normal).into();
                if normal.dot(view.eye() - a) <= 0.0 {
                    continue;
                }
                if let Some(ends) = view.project_line(a, b) {
                    let ends = ends.map(|at| rect.min + vec2(at[0] as f32, at[1] as f32));
                    painter.line_segment(ends, stroke);
                }
            }
        }
    }
}
