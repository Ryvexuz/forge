use super::*;
use crate::{
    modes_ui::draw_button,
    viewport::{StudioFramebuffer, rgb},
};

pub(crate) const ENTRY: UiRect = UiRect::new(32, 275, 172, 17);
const MINT: u32 = rgb(107, 225, 188);
const GOLD: u32 = rgb(255, 192, 85);
const WHITE: u32 = rgb(231, 238, 248);
const DIM: u32 = rgb(155, 178, 203);
const PANEL: u32 = rgb(24, 34, 49);
const MAP: UiRect = UiRect::new(390, 96, 540, 540);
const BUTTONS: [(UiRect, &str, Action); 14] = [
    (
        UiRect::new(44, 135, 204, 36),
        "SPAWN",
        A::Select(Tool::Spawn),
    ),
    (
        UiRect::new(44, 184, 204, 36),
        "CRYSTAL",
        A::Select(Tool::Crystal),
    ),
    (UiRect::new(44, 233, 204, 36), "PROP", A::Select(Tool::Prop)),
    (
        UiRect::new(44, 282, 204, 36),
        "RAISE  0.5 M",
        A::Select(Tool::Rise),
    ),
    (
        UiRect::new(44, 331, 204, 36),
        "ERASE",
        A::Select(Tool::Erase),
    ),
    (UiRect::new(44, 407, 98, 35), "UNDO", A::Undo),
    (UiRect::new(150, 407, 98, 35), "REDO", A::Redo),
    (UiRect::new(44, 480, 204, 40), "PLAY", A::Play),
    (UiRect::new(1028, 151, 196, 36), "SAVE COPY", A::Save),
    (UiRect::new(1028, 200, 196, 36), "OPEN LAST", A::Open),
    (UiRect::new(1028, 249, 196, 36), "NEW FIELD", A::Reset),
    (UiRect::new(1028, 298, 196, 36), "EXPORT GAME", A::Export),
    (
        UiRect::new(1028, 564, 196, 40),
        "BACK TO PREVIEW",
        A::Preview,
    ),
    (
        UiRect::new(44, 552, 204, 36),
        "STEP FORWARD",
        A::StepForward,
    ),
];
pub(crate) fn hit(editor: &Editor, x: i32, y: i32) -> Option<Action> {
    let playing = editor.playing.is_some();
    if !playing && MAP.contains(x, y) {
        return Some(A::Place(
            ((x - MAP.x) / 12 - 22) * 2,
            ((y - MAP.y) / 12 - 22) * 2,
        ));
    }
    BUTTONS
        .iter()
        .find(|(r, ..)| r.contains(x, y))
        .map(|v| v.2)
        .filter(|action| match action {
            A::StepForward => playing,
            A::Play | A::Preview => true,
            _ => !playing,
        })
        .or_else(|| authoring_ext::hit_ext(playing, x, y))
}

impl Editor {
    pub(crate) fn present(&self, fb: &mut StudioFramebuffer, status: &str) {
        let playing = self.playing.is_some();
        fb.fill_rect(0, 52, 1280, 668, rgb(13, 19, 31));
        fb.fill_rounded_rect(20, 76, 254, 558, 12, PANEL);
        fb.fill_rounded_rect(1004, 76, 244, 558, 12, PANEL);
        fb.draw_text(44, 97, 2, "HABIT", WHITE);
        fb.draw_text(1028, 101, 2, "TRAIL", WHITE);
        fb.draw_text(
            1028,
            128,
            1,
            if self.dirty() {
                "UNSAVED CHANGES"
            } else {
                "LEVEL EDITOR"
            },
            if self.dirty() { GOLD } else { DIM },
        );
        for (r, label, a) in BUTTONS {
            if a == A::StepForward && !playing {
                continue;
            }
            let selected = match a {
                A::Select(t) => t == self.tool && !playing,
                A::Play | A::Preview => true,
                A::Undo => !playing && self.cursor > 0,
                A::Redo => !playing && self.cursor + 1 < self.history.len(),
                A::StepForward => playing,
                A::Export => {
                    !playing && !self.dirty() && self.saved_run.is_some() && self.folder.is_some()
                }
                _ => !playing,
            };
            draw_button(
                fb,
                r,
                if a == A::Play && playing {
                    "STOP PLAY"
                } else {
                    label
                },
                MINT,
                selected,
            );
        }
        let info = if playing {
            [
                "PLAY IN EDITOR",
                "WASD   Move",
                "Q / E   Turn",
                "Space   Jump",
                "Shift   Sprint",
                "M   Mute / unmute",
            ]
        } else if self.saved_run.is_some() && !self.dirty() && self.folder.is_some() {
            [
                "RUN SAVED",
                "Add master.wav to",
                "the project folder.",
                "44.1 or 48 kHz",
                "16-bit stereo",
                "Up to 60 seconds.",
            ]
        } else {
            [
                "FIELD   /   2 M GRID",
                "Click a cell to place",
                "the selected object.",
                "Move spawn by placing",
                "it in another cell.",
                "One crystal required.",
            ]
        };
        for (i, line) in info.iter().enumerate() {
            fb.draw_text(
                1028,
                353 + i as i32 * 21,
                1,
                line,
                if i == 0 { MINT } else { WHITE },
            );
        }
        fb.draw_text(
            1028,
            490,
            1,
            if self.kit.is_some() {
                "ARTWORK PINNED"
            } else {
                "PAINT BEFORE PLAY"
            },
            GOLD,
        );
        fb.draw_text(
            1028,
            514,
            1,
            if self.folder.is_some() {
                "Project folder"
            } else {
                "Temporary scratch"
            },
            DIM,
        );
        if playing {
            fb.draw_text(340, 125, 2, "PLAY   /   STUDIO TRAIL", MINT);
            fb.draw_text(
                836,
                130,
                1,
                &format!("{:.1} / 60 s", self.recording.ticks as f64 / 60.0),
                WHITE,
            );
            let stride = fb.width();
            let pixels = fb.pixels_mut();
            for (y, row) in self.pixels.as_chunks::<{ 640 * 4 }>().0.iter().enumerate() {
                let start = (y + 180) * stride + 340;
                for (dst, p) in pixels[start..start + 640]
                    .iter_mut()
                    .zip(row.as_chunks::<4>().0)
                {
                    *dst = u32::from_le_bytes(*p)
                }
            }
            fb.draw_text(
                340,
                563,
                1,
                "Pad 1   D-pad / stick to move   A jump   B sprint   LB / RB turn",
                DIM,
            );
            fb.draw_text(340, 586, 1, self.live.status(), MINT);
            fb.draw_text(
                340,
                609,
                1,
                "Stop Play to edit. Sprint unlocks at the first crystal.",
                DIM,
            );
        } else {
            fb.draw_text(390, 69, 1, "NORTH  /  -Z", DIM);
            fb.draw_text(
                745,
                69,
                1,
                &format!("{} / 64  PLACEMENTS", self.current().0.len()),
                MINT,
            );
            fb.fill_rect(MAP.x, MAP.y, MAP.w, MAP.h, rgb(22, 43, 55));
            for i in 0..=45 {
                let tint = if i % 5 == 0 {
                    rgb(50, 84, 96)
                } else {
                    rgb(30, 56, 70)
                };
                fb.fill_rect(MAP.x + i * 12, MAP.y, 1, 540, tint);
                fb.fill_rect(MAP.x, MAP.y + i * 12, 540, 1, tint);
            }
            fb.fill_rect(655, 366, 11, 1, DIM);
            fb.fill_rect(660, 361, 1, 11, DIM);
            for &(k, x, z) in &self.current().0 {
                let (x, y) = (660 + x * 6, 366 + z * 6);
                match k {
                    Tool::Spawn => fb.fill_rounded_rect(x - 5, y - 5, 11, 11, 5, MINT),
                    Tool::Crystal => {
                        for j in -5i32..=5 {
                            let w = 5 - j.abs();
                            fb.fill_rect(x - w, y + j, 2 * w + 1, 1, GOLD)
                        }
                    }
                    Tool::Prop => fb.fill_rect(x - 4, y - 4, 9, 9, WHITE),
                    Tool::Rise => {
                        for r in [4, 16, 32] {
                            fb.stroke_rounded_rect(
                                x - r,
                                y - r,
                                r * 2,
                                r * 2,
                                r,
                                rgb(112, 179, 139),
                            );
                        }
                    }
                    Tool::Erase => {}
                }
            }
            fb.draw_text(390, 646, 1, "SPAWN", MINT);
            fb.draw_text(514, 646, 1, "CRYSTAL", GOLD);
            fb.draw_text(666, 646, 1, "PROP", WHITE);
            fb.draw_text(802, 646, 1, "TERRAIN", rgb(112, 179, 139));
        }
        authoring_ext::draw_ext_controls(
            fb,
            self.extensions(),
            &self.vfx_preview,
            self.playing.as_deref(),
        );
        fb.fill_rounded_rect(20, 671, 1228, 34, 6, PANEL);
        fb.draw_text(
            42,
            683,
            1,
            &status.chars().take(141).collect::<String>(),
            if status.starts_with("Level error") {
                GOLD
            } else {
                WHITE
            },
        );
    }
}
