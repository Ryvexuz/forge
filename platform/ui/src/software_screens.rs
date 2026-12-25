//! Pictures from the software renderer in real windows.
//!
//! For machines and tests without a graphics card. Studio itself draws with
//! the graphics card.

use std::collections::HashMap;

use egui::{Color32, ViewportId};
use window_input::ui_window::UiWindow;

use crate::app::Screens;
use crate::output::Tessellated;
use crate::software::{Image, SoftwareRenderer};

/// Shows the software renderer's pictures in windows, for machines and tests
/// without a graphics card. Studio itself draws with the graphics card.
pub struct SoftwareScreens {
    renderer: SoftwareRenderer,
    keep: bool,
    /// The last picture of every window, with [`Self::keeping_pictures`].
    pub pictures: HashMap<ViewportId, Image>,
}

impl Default for SoftwareScreens {
    fn default() -> Self {
        Self {
            renderer: SoftwareRenderer::new(Color32::BLACK),
            keep: false,
            pictures: HashMap::new(),
        }
    }
}

impl SoftwareScreens {
    /// Keeps the last picture of every window, to look at in tests.
    pub fn keeping_pictures() -> Self {
        Self {
            keep: true,
            ..Self::default()
        }
    }
}

impl Screens for SoftwareScreens {
    fn show(
        &mut self,
        id: ViewportId,
        window: &UiWindow,
        size: [u32; 2],
        frame: Tessellated,
    ) -> Result<bool, String> {
        let Ok(()) = frame.draw(&mut self.renderer, size);
        let image = &self.renderer.image;
        let bgra: Vec<u8> = image
            .pixels
            .iter()
            .flat_map(|color| [color.b(), color.g(), color.r(), 255])
            .collect();
        window.present_bgra(&bgra, image.width, image.height)?;
        if self.keep {
            self.pictures.insert(id, image.clone());
        }
        Ok(true)
    }

    fn skip(&mut self, frame: Tessellated) {
        let Ok(()) = frame.textures_only(&mut self.renderer);
    }

    fn close(&mut self, id: ViewportId) {
        self.pictures.remove(&id);
    }
}
