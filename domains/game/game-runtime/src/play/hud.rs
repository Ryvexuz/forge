//! Standalone player HUD: original 5x7 type, pixel icons and slate instrument plates.
//!
//! Everything is laid out on a logical grid of whole screen pixels (`Canvas::unit`), so a
//! 640x360 frame uses one pixel per unit and 1280x720 uses two. Frames narrower than
//! [`ROOMY_W`] or shorter than [`ROOMY_H`] units get a compact arrangement.

use super::{PlayableGame, dist_xz_sq};

type Rgb = [u8; 3];

const INK: Rgb = [244, 247, 242];
const DIM: Rgb = [176, 190, 200];
const SLATE: Rgb = [12, 18, 27];
const TRACK: Rgb = [58, 70, 84];
const AQUA: Rgb = [116, 232, 224];
const GOLD: Rgb = [250, 206, 104];
const GREEN: Rgb = [142, 226, 148];
const RED: Rgb = [255, 104, 92];
const BLUE: Rgb = [112, 190, 255];

const MARGIN: i32 = 12;
const PAD: i32 = 9;
const PLATE_ALPHA: u8 = 170;
const ROOMY_W: i32 = 560;
const ROOMY_H: i32 = 240;
/// Degrees shown either side of the compass centre.
const COMPASS_ARC: f32 = 75.0;

type Icon = [u8; 7];

const HEART: Icon = [
    0b0110110, 0b1111111, 0b1111111, 0b1111111, 0b0111110, 0b0011100, 0b0001000,
];
const BOLT: Icon = [
    0b0001100, 0b0011000, 0b0111000, 0b1111110, 0b0001110, 0b0001100, 0b0011000,
];
const CRYSTAL: Icon = [
    0b0001000, 0b0011100, 0b0110110, 0b1101111, 0b0111110, 0b0011100, 0b0001000,
];
const SOCKET: Icon = [
    0b0001000, 0b0010100, 0b0100010, 0b1000001, 0b0100010, 0b0010100, 0b0001000,
];
const SOUND: Icon = [
    0b0010010, 0b0110001, 0b1110101, 0b1110101, 0b1110101, 0b0110001, 0b0010010,
];
const MUTED: Icon = [
    0b0010000, 0b0110000, 0b1110101, 0b1110010, 0b1110101, 0b0110000, 0b0010000,
];
const LOST: Icon = [
    0b1000001, 0b0100010, 0b0010100, 0b0001000, 0b0010100, 0b0100010, 0b1000001,
];

/// A key and what it does.
type Hint = (&'static str, &'static str);

const MOVEMENT: [Hint; 3] = [("WASD", "MOVE"), ("SPACE", "JUMP"), ("SHIFT", "SPRINT")];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    Complete,
    Lost,
}

/// Clipped BGRA8 drawing surface. `w`, `h` are pixels; `cols`, `rows` are logical units.
struct Canvas<'a> {
    buf: &'a mut [u8],
    w: i32,
    h: i32,
    unit: i32,
    cols: i32,
    rows: i32,
}

impl<'a> Canvas<'a> {
    fn new(buf: &'a mut [u8], w: usize, h: usize) -> Self {
        let (w, h) = (w as i32, h as i32);
        let unit = (w / 640).min(h / 360).max(1);
        Self {
            buf,
            w,
            h,
            unit,
            cols: w / unit,
            rows: h / unit,
        }
    }

    fn roomy(&self) -> bool {
        self.cols >= ROOMY_W && self.rows >= ROOMY_H
    }

    /// Blends a rectangle given in screen pixels.
    fn px(&mut self, [x, y, w, h]: [i32; 4], col: Rgb, alpha: u8) {
        let (x0, x1) = (x.max(0), (x + w).min(self.w));
        let (y0, y1) = (y.max(0), (y + h).min(self.h));
        if x0 >= x1 {
            return;
        }
        let a = u16::from(alpha);
        for py in y0..y1 {
            let row = (py * self.w) as usize * 4;
            let span = row + x0 as usize * 4..row + x1 as usize * 4;
            let pixels = self.buf[span].as_chunks_mut::<4>().0;
            if alpha == 255 {
                pixels.fill([col[2], col[1], col[0], 255]);
                continue;
            }
            for px in pixels {
                // Opaque frames stay opaque. A transparent overlay ends up premultiplied.
                for (dst, src) in px.iter_mut().zip([col[2], col[1], col[0], 255]) {
                    *dst = ((u16::from(src) * a + u16::from(*dst) * (255 - a)) / 255) as u8;
                }
            }
        }
    }

    /// Blends a rectangle given in logical units.
    fn rect(&mut self, rect: [i32; 4], col: Rgb, alpha: u8) {
        self.px(rect.map(|v| v * self.unit), col, alpha);
    }

    /// Translucent panel with its top-left and bottom-right corners cut at 45 degrees.
    fn plate(&mut self, rect: [i32; 4], alpha: u8) {
        let [x, y, w, h] = rect.map(|v| v * self.unit);
        let cut = 5 * self.unit;
        for r in 0..h {
            let left = (cut - r).max(0);
            let right = (cut - (h - 1 - r)).max(0);
            self.px([x + left, y + r, w - left - right, 1], SLATE, alpha);
        }
    }

    /// Draws a bitmap at a screen pixel. Scaled cells get their diagonal steps filled in with
    /// half cells, which rounds bowls and slopes while leaving square corners crisp.
    fn bitmap(&mut self, x: i32, y: i32, scale: i32, rows: &[u8], cols: i32, col: Rgb) {
        let on = |c: i32, r: i32| {
            (0..cols).contains(&c)
                && usize::try_from(r)
                    .ok()
                    .and_then(|r| rows.get(r))
                    .is_some_and(|bits| (bits >> (cols - 1 - c)) & 1 != 0)
        };
        let half = scale / 2;
        for r in 0..rows.len() as i32 {
            for c in 0..cols {
                let (px, py) = (x + c * scale, y + r * scale);
                if on(c, r) {
                    self.px([px, py, scale, scale], col, 255);
                    continue;
                }
                let (up, down) = (on(c, r - 1), on(c, r + 1));
                let (left, right) = (on(c - 1, r), on(c + 1, r));
                // Only a cell tucked into exactly one corner of a stroke is a diagonal step.
                if half == 0 || up == down || left == right {
                    continue;
                }
                let cx = if left { px } else { px + scale - half };
                let cy = if up { py } else { py + scale - half };
                self.px([cx, cy, half, half], col, 255);
            }
        }
    }

    fn icon(&mut self, x: i32, y: i32, scale: i32, icon: &Icon, col: Rgb) {
        let u = self.unit;
        self.bitmap(x * u, y * u, scale * u, icon, 7, col);
    }

    /// Draws text whose origin and scale are in screen pixels.
    fn text_px(&mut self, mut x: i32, y: i32, scale: i32, text: &str, col: Rgb) {
        for ch in text.chars() {
            let (skip, width) = metrics(ch);
            self.bitmap(x - skip * scale, y, scale, &glyph(ch), 5, col);
            x += (width + 1) * scale;
        }
    }

    fn flat_text(&mut self, x: i32, y: i32, text: &str, col: Rgb) {
        let u = self.unit;
        self.text_px(x * u, y * u, u, text, col);
    }

    /// Text over a one-unit drop shadow.
    fn text(&mut self, x: i32, y: i32, scale: i32, text: &str, col: Rgb) {
        let u = self.unit;
        self.text_px(x * u, (y + 1) * u, scale * u, text, SLATE);
        self.text_px(x * u, y * u, scale * u, text, col);
    }

    /// Slanted gauge with quarter marks.
    fn gauge(&mut self, x: i32, y: i32, w: i32, fraction: f32, col: Rgb) {
        let u = self.unit;
        let (w, h) = (w * u, 5 * u);
        let fill = (w as f32 * fraction.clamp(0.0, 1.0)) as i32;
        for r in 0..h {
            let (px, py) = (x * u + (h - 1 - r) / 2, y * u + r);
            self.px([px, py, w, 1], TRACK, 215);
            self.px([px, py, fill, 1], col, 255);
            for quarter in 1..4 {
                self.px([px + w * quarter / 4, py, (u / 2).max(1), 1], SLATE, 255);
            }
        }
    }

    fn hints(&mut self, mut x: i32, y: i32, hints: &[Hint], prominent: bool) {
        let (cap, key_col, label_col) = if prominent {
            (INK, SLATE, INK)
        } else {
            (TRACK, INK, DIM)
        };
        for &(key, label) in hints {
            let w = text_width(key, 1) + 8;
            self.rect([x + 1, y, w - 2, 11], cap, 235);
            self.rect([x, y + 1, 1, 9], cap, 235);
            self.rect([x + w - 1, y + 1, 1, 9], cap, 235);
            self.rect([x + 1, y + 11, w - 2, 1], DIM, 150);
            self.flat_text(x + 4, y + 2, key, key_col);
            self.text(x + w + 4, y + 2, 1, label, label_col);
            x += w + 4 + text_width(label, 1) + 10;
        }
    }
}

fn hints_width(hints: &[Hint]) -> i32 {
    let each = |&(key, label): &Hint| text_width(key, 1) + 12 + text_width(label, 1);
    hints.iter().map(each).sum::<i32>() + 10 * (hints.len() as i32 - 1)
}

impl PlayableGame {
    pub(super) fn render_hud(&self, buf: &mut [u8], w: usize, h: usize) {
        let ending = if !self.crystals.is_empty() && self.score() == self.crystals.len() {
            Some(Ending::Complete)
        } else if self.health <= 0 {
            Some(Ending::Lost)
        } else {
            None
        };
        let c = &mut Canvas::new(buf, w, h);
        if ending.is_some() {
            c.px([0, 0, c.w, c.h], SLATE, 96);
        }
        self.hud_objective(c);
        self.hud_clock_and_stats(c);
        if let Some(ending) = ending {
            self.hud_ending(c, ending);
        } else {
            self.hud_compass(c);
            let vitals_w = self.hud_vitals(c);
            self.hud_controls(c, vitals_w);
        }
        self.hud_toast(c, ending.is_some());
    }

    /// Top left: stage, biome and one pip per crystal.
    fn hud_objective(&self, c: &mut Canvas) {
        let roomy = c.roomy();
        let stages = self.campaign_levels.len();
        let stage = match (stages > 1, roomy) {
            (true, true) => format!("STAGE {}/{stages}", self.campaign_index + 1),
            (true, false) => format!("{}/{stages}", self.campaign_index + 1),
            (false, true) => "BROADSWORD".to_owned(),
            (false, false) => String::new(),
        };
        let stage_w = match text_width(&stage, 1) {
            0 => 0,
            w => w + 7,
        };
        let biome = self.biome_theme.label;
        let (score, total) = (self.score(), self.crystals.len());
        let count = format!("{score}/{total}");
        let combo = if self.combo > 1 {
            format!("X{}", self.combo)
        } else {
            String::new()
        };
        // Many crystals, or a small frame, collapse the pips to one icon.
        let pips = if roomy && (1..=8).contains(&total) {
            total
        } else {
            1
        };
        let pips_w = pips as i32 * 10 + 4;
        let count_w = text_width(&count, 1);
        let tally_w = match text_width(&combo, 1) {
            0 => pips_w + count_w,
            w => pips_w + count_w + 6 + w,
        };
        let inner = (stage_w + text_width(biome, 1)).max(tally_w);
        c.plate([MARGIN, MARGIN, inner + 2 * PAD, 33], PLATE_ALPHA);

        let (x, y) = (MARGIN + PAD, MARGIN + 19);
        c.text(x, MARGIN + 6, 1, &stage, DIM);
        c.text(x + stage_w, MARGIN + 6, 1, biome, INK);
        for i in 0..pips {
            let (icon, col) = if pips != total || i < score {
                (&CRYSTAL, AQUA)
            } else {
                (&SOCKET, DIM)
            };
            c.icon(x + i as i32 * 10, y, 1, icon, col);
        }
        c.text(x + pips_w, y, 1, &count, INK);
        c.text(x + pips_w + count_w + 6, y, 1, &combo, GOLD);
    }

    /// Top right: run timer and sound state, with renderer statistics as a footnote.
    fn hud_clock_and_stats(&self, c: &mut Canvas) {
        let roomy = c.roomy();
        let tenths = (self
            .mission_completed_at
            .unwrap_or(self.elapsed_secs)
            .max(0.0)
            * 10.0) as u32;
        let time = format!(
            "{:02}:{:02}.{}",
            tenths / 600,
            tenths / 10 % 60,
            tenths % 10
        );
        let scale = if roomy { 2 } else { 1 };
        let time_w = text_width(&time, scale);
        let (w, h) = (time_w + 13 + 2 * PAD, 7 * scale + 12);
        let x = c.cols - MARGIN - w;
        c.plate([x, MARGIN, w, h], PLATE_ALPHA);
        c.text(x + PAD, MARGIN + 6, scale, &time, INK);
        let (icon, col) = if self.audio_muted {
            (&MUTED, RED)
        } else {
            (&SOUND, DIM)
        };
        let icon_y = MARGIN + 6 + (7 * scale - 7) / 2;
        c.icon(x + PAD + time_w + 6, icon_y, 1, icon, col);

        let tris = format!(
            "TRIS {}/{}",
            self.last_cut.active_tris, self.dag.source_tri_count
        );
        let rest = format!(
            "VOXELS {}   ASSETS {}   COPIES {}",
            self.last_cut.voxel_bricks.len(),
            self.asset_count,
            self.core_copies
        );
        let lines = if roomy {
            vec![format!("{tris}   {rest}")]
        } else {
            vec![tris, rest]
        };
        let s = (c.unit / 2).max(1);
        let right = (c.cols - MARGIN) * c.unit;
        let mut y = (MARGIN + h + 3) * c.unit;
        for line in &lines {
            let w = text_width(line, s) + 8 * s;
            c.px([right - w, y, w, 13 * s], SLATE, 120);
            c.text_px(right - w + 4 * s, y + 3 * s, s, line, DIM);
            y += 13 * s;
        }
    }

    /// Top centre: heading strip with the nearest uncollected crystal as its waypoint.
    fn hud_compass(&self, c: &mut Canvas) {
        let Some(nearest) = self
            .crystals
            .iter()
            .filter(|crystal| !crystal.collected)
            .min_by(|a, b| {
                dist_xz_sq(self.player_pos, a.pos).total_cmp(&dist_xz_sq(self.player_pos, b.pos))
            })
        else {
            return;
        };
        let dx = nearest.pos[0] - self.player_pos[0];
        let dz = nearest.pos[2] - self.player_pos[2];
        let dist = dx.hypot(dz);
        // Camera yaw zero looks along -Z (north) and grows clockwise.
        let heading = self.cam_yaw.to_degrees();
        let bearing = if dist > 1e-4 {
            wrap_degrees(dx.atan2(-dz).to_degrees() - heading)
        } else {
            0.0
        };

        let half = if c.roomy() { 84 } else { 48 };
        let (mid, y) = (c.cols / 2, MARGIN);
        let offset = |deg: f32| (deg / COMPASS_ARC * half as f32).round() as i32;
        c.plate([mid - half - 8, y, 2 * half + 16, 19], 150);
        for mark in (0..360).step_by(15) {
            let deg = wrap_degrees(mark as f32 - heading);
            if deg.abs() > COMPASS_ARC {
                continue;
            }
            let x = mid + offset(deg);
            let cardinal = match mark {
                0 => "N",
                90 => "E",
                180 => "S",
                270 => "W",
                _ => {
                    let tall = if mark % 45 == 0 { 5 } else { 3 };
                    c.rect([x, y + 8, 1, tall], DIM, 190);
                    continue;
                }
            };
            c.text(x - 2, y + 6, 1, cardinal, INK);
        }

        let x = mid + offset(bearing).clamp(6 - half, half - 6);
        c.plate([x - 6, y + 3, 13, 13], 235);
        c.icon(x - 3, y + 6, 1, &CRYSTAL, AQUA);
        if bearing.abs() > COMPASS_ARC {
            // Off the strip: point the shorter way round.
            let side = if bearing > 0.0 { 1 } else { -1 };
            for k in 0..4 {
                c.rect([x + side * (11 - k), y + 9 - k, 1, 2 * k + 1], GOLD, 255);
            }
        }
        c.rect([mid, y + 16, 1, 3], INK, 255);

        let behind = if bearing.abs() > 120.0 { " BEHIND" } else { "" };
        let label = format!("{dist:.0}M{behind}");
        let w = text_width(&label, 1);
        c.plate([mid - w / 2 - 7, y + 21, w + 14, 13], 150);
        c.text(mid - w / 2, y + 24, 1, &label, AQUA);
    }

    /// Bottom left: health and stamina. Returns the plate width.
    fn hud_vitals(&self, c: &mut Canvas) -> i32 {
        let gauge_w = if c.roomy() { 110 } else { 64 };
        let w = 13 + gauge_w + 26 + 2 * PAD;
        let y = c.rows - MARGIN - 34;
        let x = MARGIN + PAD;
        let health_col = if self.health > 50 {
            GREEN
        } else if self.health > 25 {
            GOLD
        } else {
            RED
        };
        c.plate([MARGIN, y, w, 34], PLATE_ALPHA);
        let rows = [
            (&HEART, health_col, health_col, INK, self.health as f32),
            (&BOLT, GOLD, BLUE, DIM, self.stamina),
        ];
        for (i, (icon, icon_col, bar_col, text_col, value)) in rows.into_iter().enumerate() {
            let y = y + 7 + 13 * i as i32;
            c.icon(x, y, 1, icon, icon_col);
            c.gauge(x + 13, y + 1, gauge_w, value / 100.0, bar_col);
            let value = format!("{value:.0}");
            let value_x = MARGIN + w - PAD - text_width(&value, 1);
            c.text(value_x, y, 1, &value, text_col);
        }
        w
    }

    /// Bottom right: key legend, left out when the frame has no room beside the vitals.
    fn hud_controls(&self, c: &mut Canvas, vitals_w: i32) {
        let mut session = vec![("M", "MUTE")];
        if self.campaign_levels.len() > 1 {
            session.push(("N", "NEXT"));
        }
        session.extend([("R", "RESET"), ("ESC", "QUIT")]);
        let (move_w, session_w) = (hints_width(&MOVEMENT), hints_width(&session));
        let w = move_w.max(session_w) + 2 * PAD;
        if w > c.cols - 2 * MARGIN - vitals_w - 10 {
            return;
        }
        let (right, y) = (c.cols - MARGIN, c.rows - MARGIN - 34);
        c.plate([right - w, y, w, 34], PLATE_ALPHA);
        c.hints(right - PAD - move_w, y + 4, &MOVEMENT, false);
        c.hints(right - PAD - session_w, y + 19, &session, false);
    }

    /// Full-width band that replaces the compass, vitals and legend once the run is over.
    fn hud_ending(&self, c: &mut Canvas, ending: Ending) {
        let (title, summary, accent, emblem) = match ending {
            Ending::Complete => (
                "MISSION COMPLETE",
                "ALL CRYSTALS RECOVERED".to_owned(),
                AQUA,
                &CRYSTAL,
            ),
            Ending::Lost => (
                "SIGNAL LOST",
                format!(
                    "{} OF {} CRYSTALS RECOVERED",
                    self.score(),
                    self.crystals.len()
                ),
                RED,
                &LOST,
            ),
        };
        let mut actions = Vec::with_capacity(3);
        if ending == Ending::Complete && self.campaign_levels.len() > 1 {
            actions.push(("N", "NEXT STAGE"));
        }
        actions.push(match ending {
            Ending::Complete => ("R", "REPLAY"),
            Ending::Lost => ("R", "RESPAWN"),
        });
        actions.push(("ESC", "QUIT"));

        let (scale, top) = if c.roomy() {
            (3, (c.rows * 17 / 100).max(MARGIN + 38))
        } else {
            let scale = if c.cols >= 220 { 2 } else { 1 };
            (scale, (c.rows - 82).clamp(0, 66))
        };
        let (u, mid) = (c.unit, c.cols / 2);
        let title_h = 7 * scale;
        c.px([0, top * u, c.w, (title_h + 66) * u], SLATE, 190);

        // Hairlines fade outward from the emblem.
        let reach = (mid - MARGIN).clamp(0, 150) * u;
        for k in 0..reach {
            let alpha = (255 - 255 * k / reach) as u8;
            for x in [mid * u + 12 * u + k, mid * u - 12 * u - k] {
                c.px([x, top * u, 1, u], accent, alpha);
            }
        }
        c.plate([mid - 11, top - 10, 22, 21], 255);
        c.icon(mid - 7, top - 7, 2, emblem, accent);

        let title_x = mid - text_width(title, scale) / 2;
        c.text(title_x, top + 15, scale, title, INK);
        let summary_x = mid - text_width(&summary, 1) / 2;
        c.text(summary_x, top + 22 + title_h, 1, &summary, accent);
        let actions_x = mid - hints_width(&actions) / 2;
        c.hints(actions_x, top + 42 + title_h, &actions, true);
    }

    /// Stage and hot-reload notices sit under the compass, or at the foot of an ended run.
    fn hud_toast(&self, c: &mut Canvas, ended: bool) {
        let Some(toast) = &self.hot_reload_toast else {
            return;
        };
        let room = c.cols - 2 * MARGIN - 24;
        // Measure the visible UTF-8 prefix once, including when even the
        // plate alone is wider than the viewport.
        let mut width = -1;
        let mut end = 0;
        for (start, ch) in toast.char_indices() {
            width += metrics(ch).1 + 1;
            if width > room {
                break;
            }
            end = start + ch.len_utf8();
        }
        let text = &toast[..end];
        if text.is_empty() {
            return;
        }
        let w = text_width(text, 1) + 24;
        let x = (c.cols - w) / 2;
        let y = if ended {
            c.rows - MARGIN - 19
        } else {
            MARGIN + 42
        };
        c.plate([x, y, w, 17], 190);
        c.rect([x + 7, y + 6, 2, 5], AQUA, 255);
        c.text(x + 14, y + 5, 1, text, INK);
    }
}

fn wrap_degrees(deg: f32) -> f32 {
    (deg + 180.0).rem_euclid(360.0) - 180.0
}

/// Blank columns left of a glyph and its inked width. Digits keep the full cell so that
/// changing numbers do not shift.
fn metrics(ch: char) -> (i32, i32) {
    if ch.is_ascii_digit() {
        return (0, 5);
    }
    let ink = glyph(ch).iter().fold(0_u8, |all, row| all | row);
    if ink == 0 {
        return (0, 3);
    }
    let left = ink.leading_zeros() as i32 - 3;
    (left, 5 - left - ink.trailing_zeros() as i32)
}

/// Width without trailing letter space; zero for empty text.
fn text_width(text: &str, scale: i32) -> i32 {
    let cells: i32 = text.chars().map(|ch| metrics(ch).1 + 1).sum();
    (cells - 1).max(0) * scale
}

/// Original 5x7 capitals, five bits per row. Unknown characters draw a hollow box.
fn glyph(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '0' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110,
        ],
        ':' => [
            0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '_' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111,
        ],
        '/' => [
            0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000,
        ],
        '|' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        '(' => [
            0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010,
        ],
        ')' => [
            0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000,
        ],
        ' ' => [0b00000; 7],
        _ => [
            0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 640;
    const H: usize = 360;
    const GREY: u8 = 128;

    fn hud(game: &PlayableGame, w: usize, h: usize) -> Vec<u8> {
        let mut buf = vec![GREY; w * h * 4];
        game.render_hud(&mut buf, w, h);
        buf
    }

    fn touched(buf: &[u8], [x0, y0, x1, y1]: [usize; 4]) -> bool {
        (y0..y1).any(|y| {
            buf[(y * W + x0) * 4..(y * W + x1) * 4]
                .iter()
                .any(|&v| v != GREY)
        })
    }

    #[test]
    fn mission_clock_stops_at_pickup_and_restarts_on_reset() {
        let mut game = PlayableGame::new();
        for crystal in &mut game.crystals {
            crystal.collected = true;
        }
        game.step(&Default::default(), 0.02);
        let completion = game.elapsed_secs;
        let final_hud = hud(&game, W, H);
        for _ in 0..10 {
            game.step(&Default::default(), 0.02);
        }
        assert!(game.elapsed_secs > completion);
        assert_eq!(game.mission_completed_at, Some(completion));
        assert!(hud(&game, W, H) == final_hud);
        game.reset();
        assert_eq!(game.mission_completed_at, None);
        assert_eq!(game.elapsed_secs, 0.);
    }

    #[test]
    fn every_state_fits_any_frame_size() {
        let mut game = PlayableGame::new();
        game.hot_reload_toast = Some("RELOADED: A_RATHER_LONG_LEVEL_NAME \u{e9}".repeat(4));
        for ending in 0..3 {
            game.health = if ending == 1 { 0 } else { 100 };
            for crystal in &mut game.crystals {
                crystal.collected = ending == 2;
            }
            // Every plate falls outside a one-pixel frame; it only has to clip.
            hud(&game, 1, 1);
            for (w, h) in [(64, 36), (320, 180), (360, 900), (1600, 300), (1920, 1080)] {
                assert!(hud(&game, w, h).iter().any(|&v| v != GREY), "{w}x{h}");
            }
        }
    }

    #[test]
    fn play_area_stays_clear_until_the_run_ends() {
        let mut game = PlayableGame::new();
        let centre = [160, 80, 480, 300];
        let playing = hud(&game, W, H);
        assert!(!touched(&playing, centre));
        assert!(touched(&playing, [12, 314, 180, 348]), "vitals");
        assert!(touched(&playing, [400, 314, 628, 348]), "controls");
        game.health = 0;
        assert!(touched(&hud(&game, W, H), centre));
    }

    #[test]
    fn waypoint_moves_to_the_side_the_crystal_is_on() {
        let mut game = PlayableGame::new();
        game.crystals.truncate(1);
        game.player_pos = [0.0; 3];
        game.cam_yaw = 0.0;
        let mut marker_x = |pos| {
            game.crystals[0].pos = pos;
            let buf = hud(&game, W, H);
            let aqua = [AQUA[2], AQUA[1], AQUA[0], 255];
            let row = &buf[(MARGIN as usize + 9) * W * 4..][..W * 4];
            let hits: Vec<_> = (228..412).filter(|x| row[x * 4..][..4] == aqua).collect();
            assert!(!hits.is_empty());
            hits.iter().sum::<usize>() / hits.len()
        };
        let ahead = marker_x([0.0, 0.0, -10.0]);
        let right = marker_x([10.0, 0.0, -10.0]);
        let left = marker_x([-10.0, 0.0, -10.0]);
        let behind_right = marker_x([5.0, 0.0, 10.0]);
        assert!(ahead.abs_diff(W / 2) <= 1);
        assert!(left < ahead && ahead < right && right < behind_right);
    }
}
