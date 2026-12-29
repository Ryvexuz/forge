//! What a cutscene puts over the picture: black bars, a colour, and what somebody says. The game
//! and the editor of cutscenes show it with the same nodes.

use std::sync::Arc;

use game_ui::{Align, Atlas, Fill, Kind, Node, Paint, Prop, Size, TextAlign, Ui};
use gpu::flat::FlatRenderer;
use gpu::{GpuContext, GpuError, wgpu};
use words::{Book, Language, Reader};

use super::languages::with_engine;
use super::overlay::draw_paint;
use super::screen::{ABOVE, BELOW, SHADOW, UNITS, layer};
use super::sequences::Cover;

const SCENE: &str = "\u{1}scene";
const LINES: &str = "\u{1}lines";

/// Shows `now` in `ui`, which has `old` so far. Bars and colour are behind what scripts show, and
/// the lines are in front of it.
pub(super) fn put_cover(ui: &mut Ui, old: &Cover, now: &Cover) {
    let Cover { fade, bars, lines } = now;
    if (&old.fade, old.bars) != (fade, *bars) {
        let mut parts = Vec::new();
        let edges = |edges: [usize; 3]| edges.map(|edge| Prop::Edge(edge, Size::Units(0.0)));
        let filled = |color: [f32; 4]| Prop::Background(Fill::plain(color));
        if *bars > 0.0 {
            for edge in [1, 3] {
                let bar = Node::new(Kind::Stack).with(edges([0, 2, edge]));
                let high = Prop::Height(Size::Share(bars / 2.0));
                parts.push(bar.with([high, filled([0.0, 0.0, 0.0, 1.0])]));
            }
        }
        if fade.1 > 0.0 {
            let all = Node::new(Kind::Stack).with(edges([0, 1, 2]));
            let [r, g, b] = fade.0;
            let color = filled([r, g, b, fade.1]);
            parts.push(all.with([Prop::Edge(3, Size::Units(0.0)), color]));
        }
        match parts.is_empty() {
            true => ui.close(SCENE),
            false => {
                let node = Node::new(Kind::Stack).with([Prop::Through(true)]);
                ui.show(SCENE, node.holding(parts), layer(BELOW - 1));
            }
        }
    }
    if old.lines != *lines {
        if lines.is_empty() {
            ui.close(LINES);
            return;
        }
        let rows = lines.iter().map(|(who, text)| {
            let text = match who {
                // Languages put different marks between the two.
                Some(who) => {
                    let values = [("who", who), ("text", text)];
                    let values = values.map(|(name, v)| (name.to_owned(), v.as_str().into()));
                    words::live("engine.line", &values.into())
                }
                None => text.clone(),
            };
            Node::text(&text).with([
                Prop::TextSize(0.04 * UNITS),
                Prop::TextAlign(TextAlign::Center),
                SHADOW,
            ])
        });
        let column = Node::new(Kind::Column).with([
            Prop::Edge(0, Size::Share(0.15)),
            Prop::Edge(2, Size::Share(0.15)),
            // In the middle of a usual black bar.
            Prop::Edge(3, Size::Share(0.035)),
            Prop::Align(Align::Center),
            Prop::Gap([8.0; 2]),
        ]);
        let node = Node::new(Kind::Stack).with([Prop::Through(true)]);
        let node = node.holding([column.holding(rows)]);
        ui.show(LINES, node, layer(ABOVE - 1));
    }
}

/// Draws a [`Cover`] over a picture without a game, for whoever edits a cutscene.
pub struct CoverScreen {
    ui: Ui,
    /// The texts of the game that `ui` has, and in which language.
    words: (Arc<Book>, Option<Language>),
    cover: Cover,
    flat: Option<FlatRenderer>,
}

impl Default for CoverScreen {
    fn default() -> Self {
        let mut ui = Ui::default();
        ui.set_words(Reader::new(with_engine(Book::default()), None));
        Self {
            ui,
            words: Default::default(),
            cover: Cover::default(),
            flat: None,
        }
    }
}

impl CoverScreen {
    /// Lines that are texts of `book` show in `language` from now on. None is that of the source.
    /// Returns whether anything is another one than before.
    pub fn speak(&mut self, book: &Arc<Book>, language: Option<&Language>) -> bool {
        if Arc::ptr_eq(book, &self.words.0) && language == self.words.1.as_ref() {
            return false;
        }
        self.words = (book.clone(), language.cloned());
        let book = with_engine((**book).clone());
        self.ui.set_words(Reader::new(book, language.cloned()));
        true
    }

    /// Takes what to show over a picture of `size` pixels.
    pub fn show(&mut self, cover: &Cover, size: [f32; 2]) {
        put_cover(&mut self.ui, &self.cover, cover);
        self.cover.clone_from(cover);
        self.ui.frame(0.0, size);
        self.ui.repaint();
    }

    /// What to draw, in pixels, and the letters for it.
    pub fn paint(&self) -> (&Paint, &Atlas) {
        (self.ui.painted(), self.ui.atlas())
    }

    /// Draws `cover` over `target`, which has `size` pixels.
    pub fn draw(
        &mut self,
        cover: &Cover,
        ctx: &Arc<GpuContext>,
        format: wgpu::TextureFormat,
        target: &wgpu::TextureView,
        size: (u32, u32),
    ) -> Result<(), GpuError> {
        self.show(cover, [size.0 as f32, size.1 as f32]);
        if self.ui.painted().quads.is_empty() {
            return Ok(());
        }
        let flat = (self.flat).get_or_insert_with(|| FlatRenderer::new(ctx.clone(), format));
        draw_paint(
            flat,
            (self.ui.painted(), self.ui.atlas()),
            &[],
            target,
            size,
        )
    }

    /// Starts over, for a new graphics device.
    pub fn forget(&mut self) {
        self.flat = None;
    }
}
