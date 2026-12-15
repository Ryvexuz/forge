//! Live Image Studio preview of the game runtime's runner.
//! The preview owns its simulation, but reads each render request from Studio's document.
mod study;
pub use study::StudyLevel;

use std::sync::Arc;

use asset_db::AssetId;
use game_runtime::play::{PlayableGame, RunnerMaterial};
use live_link::LiveDocument;

use crate::viewport::{StudioFramebuffer, VIEWPORT_RECT, rgb};

const WIDTH: usize = 640;
const HEIGHT: usize = 360;

pub struct GamePreview {
    game: PlayableGame,
    enabled: bool,
    pixels: Vec<u8>,
    bound: Option<AssetId>,
    submitted: Option<Arc<RunnerMaterial>>,
    error: Option<String>,
}

impl GamePreview {
    pub(crate) fn new() -> Self {
        Self {
            game: PlayableGame::new(),
            enabled: false,
            pixels: vec![0; WIDTH * HEIGHT * 4],
            bound: None,
            submitted: None,
            error: None,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn elapsed_secs(&self) -> f32 {
        self.game.elapsed_secs
    }

    /// Pin for the last successful game frame. Failed draws clear it.
    pub fn material(&self) -> Option<&Arc<RunnerMaterial>> {
        self.submitted.as_ref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub(crate) fn bound(&self) -> Option<AssetId> {
        self.bound
    }

    pub(crate) fn invalidate(&mut self) {
        self.submitted = None;
        self.bound = None;
        self.error = None;
    }

    pub(crate) fn frame(&mut self, doc: &mut LiveDocument, generation: u64, paused: bool) {
        // The runtime observes identity before decoding, even for malformed
        // input. Keep that ID so an explicit rebind can recover the first draw.
        if self.bound.is_none() {
            self.bound = doc.db.get_by_uri(crate::session::SOURCE).map(|s| s.id);
        }
        if !paused {
            self.game.step(&Default::default(), 1.0 / 60.0);
        }
        let request = self
            .game
            .render_preview_with_document(doc, generation, &mut self.pixels, WIDTH, HEIGHT)
            .and_then(|token| {
                // The general renderer supports additional sizes. Present only
                // the image layout accepted by Studio's bound DCC material.
                let pin = token.revision();
                let source = doc.db.get(pin.id).ok_or("missing hero source")?;
                crate::studio_shell::interactive::validate_hero_layout(pin, source.payload.len())?;
                Ok(token)
            });
        match request {
            Ok(request) => {
                self.bound = Some(request.revision().id);
                self.submitted = Some(request);
                self.error = None;
            }
            Err(error) => {
                self.submitted = None;
                self.error = Some(error);
            }
        }
    }

    pub(crate) fn present(&self, fb: &mut StudioFramebuffer, paused: bool) {
        let (x, y, w, h) = VIEWPORT_RECT;
        let left = x + (w - WIDTH as i32) / 2;
        let top = y + (h - HEIGHT as i32) / 2;
        let accent = rgb(108, 224, 192);
        fb.fill_rect(x, y, w, h, rgb(15, 20, 29));
        fb.draw_text(
            left,
            top - 50,
            2,
            "RUNNER  /  GAME PREVIEW",
            rgb(237, 241, 250),
        );
        fb.draw_text(
            left + 510,
            top - 46,
            1,
            if paused { "CPU   PAUSED" } else { "CPU   LIVE" },
            accent,
        );
        let Some(material) = &self.submitted else {
            fb.draw_text(
                left,
                top + 120,
                2,
                "MATERIAL UNAVAILABLE",
                rgb(255, 173, 100),
            );
            fb.draw_text(
                left,
                top + 155,
                1,
                self.error().unwrap_or("No current frame"),
                rgb(233, 238, 248),
            );
            fb.draw_text(
                left,
                top + 178,
                1,
                "Paint a texture or use the DCC preset to rebind its source.",
                accent,
            );
            return;
        };

        // Studio stores top-down 0xAARRGGBB pixels. Keep the runner output at
        // its native preview resolution without resampling or swapping channels.
        let stride = fb.width();
        let dst = fb.pixels_mut();
        for (y, row) in self
            .pixels
            .as_chunks::<{ WIDTH * 4 }>()
            .0
            .iter()
            .enumerate()
        {
            let offset = (top as usize + y) * stride + left as usize;
            for (out, pixel) in dst[offset..offset + WIDTH]
                .iter_mut()
                .zip(row.as_chunks::<4>().0)
            {
                *out = u32::from_le_bytes(*pixel);
            }
        }
        let pin = material.revision();
        let label = format!(
            "HERO  /  BASE COLOR     ID {}     v{}     SHA-256 {}",
            pin.id.0,
            pin.version,
            &pin.payload_sha256[..12]
        );
        fb.draw_text(left, top + HEIGHT as i32 + 24, 1, &label, accent);
        fb.draw_text(
            left,
            top + HEIGHT as i32 + 47,
            1,
            "Paint on the left. Choose DCC for the hero or GAME VIEW to return.",
            rgb(165, 179, 202),
        );
    }
}
