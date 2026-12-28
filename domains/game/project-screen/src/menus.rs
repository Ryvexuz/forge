//! Pictures of menus and displays, laid out as in the game.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use asset_db::catalog::resolve_uri;
use game_runtime::world::{WORDS_FOLDER, draw_paint};
use game_ui::{Affine, FileUse, Options, Quad, ScreenDef, Source, Ui};
use gpu::flat::FlatRenderer;
use gpu::scene::{Camera, Environment, Frame, Picture};
use words::{Book, Reader};

use crate::folder_of;
use crate::models::{Failed, Painter, small};
use crate::shrink::Small;

const NAME: &str = "screen";
/// Words are drawn large enough to stay words, however small the picture is.
const LEAST: u32 = 960;
/// Behind the menu, where a game would be.
const BEHIND: [f32; 4] = [0.11, 0.12, 0.15, 1.0];
/// Seconds after which whatever flies in has arrived.
const ARRIVED: f32 = 5.0;

impl Painter {
    pub(crate) fn menu(&mut self, root: &Path, path: &str, edge: usize) -> Result<Small, Failed> {
        let text = fs::read_to_string(root.join(path)).map_err(|e| Failed::File(e.to_string()))?;
        let mut screen = ScreenDef::from_json(&text).map_err(Failed::File)?;
        let mut ui = Ui::default();
        // In the language that the texts are written in. A mistake in them shows in their editor.
        let words = Book::open(&root.join(WORDS_FOLDER)).unwrap_or_default();
        for font in words.fonts(words.source()) {
            if let Ok(bytes) = fs::read(root.join(font)) {
                // Without it, the letters come from the other fonts.
                let _ = ui.add_font(font, bytes);
            }
        }
        ui.set_words(Reader::new(Arc::new(words), None));
        let mut pictures = Vec::new();
        let mut known = BTreeSet::new();
        // What is not there is left out, as the editor does.
        let mut read = |what: FileUse, file: &mut String| {
            if known.contains(&(what, file.clone())) {
                return Ok(());
            }
            let path = resolve_uri(folder_of(path), file);
            let bytes = path.and_then(|path| fs::read(root.join(path)).ok());
            let there = match (what, bytes) {
                (_, None) => false,
                (FileUse::Font, Some(bytes)) => ui.add_font(file, bytes).is_ok(),
                (FileUse::Picture, Some(bytes)) => match Picture::from_file(&bytes) {
                    Ok(picture) => {
                        ui.add_image(file, [picture.width, picture.height]);
                        pictures.push((file.clone(), picture));
                        true
                    }
                    Err(_) => false,
                },
            };
            if there {
                known.insert((what, file.clone()));
            } else {
                file.clear();
            }
            Ok(())
        };
        screen.files_mut(&mut read).map_err(Failed::File)?;
        ui.show(
            NAME,
            screen.node().map_err(Failed::File)?,
            Options::default(),
        );
        let width = (edge as u32 * 2).max(LEAST);
        let size = [width, width * 9 / 16];
        let points = size.map(|side| side as f32);
        ui.frame(0.0, points);
        ui.frame(ARRIVED, points);
        let mut paint = ui.paint();
        paint.quads.insert(
            0,
            Quad {
                place: Affine::NONE,
                rect: [0.0, 0.0, points[0], points[1]],
                source: Source::Plain,
                part: [0.0, 0.0, 1.0, 1.0],
                radius: [0.0; 4],
                colors: [BEHIND; 2],
                along: [0.0, 1.0],
                border: 0.0,
                border_color: [0.0; 4],
                blur: 0.0,
                clip: None,
            },
        );

        let card = self.capture.renderer().context().clone();
        let mut flat = FlatRenderer::new(card, self.capture.format());
        let mut ids = Vec::new();
        for name in &paint.images {
            let picture = pictures.iter().find(|(known, _)| known == name);
            // One that the card has no room for is left out.
            ids.push(picture.and_then(|(_, picture)| {
                flat.add_picture(picture.width, picture.height, &picture.rgba)
                    .ok()
            }));
        }
        let camera = Camera::look_at([0.0, 0.0, 1.0], [0.0; 3], 1.0);
        let frame = Frame::new(camera, Environment::default());
        let drawn = self
            .capture
            .capture_with(&frame, size[0], size[1], |target, size| {
                draw_paint(&mut flat, (&paint, ui.atlas()), &ids, target, size)
            });
        drawn
            .map(|drawn| small(&drawn, edge))
            .map_err(|error| self.failed(error))
    }
}
