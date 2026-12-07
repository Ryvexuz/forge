//! Software UI & lit 3D wireframe+shaded studio viewport renderer (`1280 x 720`).

use studio_shell::{StudioId, StudioMode, StudioPreset, WorkflowOutcome};

pub const VIEWPORT_WIDTH: usize = 1280;
pub const VIEWPORT_HEIGHT: usize = 720;

pub const TOP_BAR_HEIGHT: i32 = 52;
const BRAND_LEFT: i32 = 12;
const BRAND_WIDTH: i32 = 152;
const TAB_AREA_LEFT: i32 = 176;
const TAB_WIDTH: i32 = 117;
const TAB_GAP: i32 = 4;
const TAB_TOP: i32 = 8;
const TAB_HEIGHT: i32 = 36;

pub const STUDIO_ORDER: [StudioId; 9] = [
    StudioId::Dcc,
    StudioId::ImageTexture,
    StudioId::Cad,
    StudioId::Media,
    StudioId::Audio,
    StudioId::SimAnalysis,
    StudioId::DevSelfHost,
    StudioId::Eda,
    StudioId::Geo,
];

#[inline]
pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    rgba(r, g, b, 255)
}

pub fn studio_short_label(studio: StudioId) -> &'static str {
    match studio {
        StudioId::Dcc => "DCC",
        StudioId::ImageTexture => "IMAGE",
        StudioId::Cad => "CAD",
        StudioId::Media => "MEDIA",
        StudioId::Audio => "AUDIO",
        StudioId::SimAnalysis => "SIM",
        StudioId::DevSelfHost => "DEV",
        StudioId::Eda => "EDA",
        StudioId::Geo => "GEO",
    }
}

pub fn studio_accent_color(studio: StudioId) -> u32 {
    match studio {
        StudioId::Dcc => rgb(245, 130, 62),
        StudioId::ImageTexture => rgb(232, 92, 148),
        StudioId::Cad => rgb(72, 168, 245),
        StudioId::Media => rgb(172, 114, 245),
        StudioId::Audio => rgb(64, 206, 168),
        StudioId::SimAnalysis => rgb(242, 184, 58),
        StudioId::DevSelfHost => rgb(104, 214, 112),
        StudioId::Eda => rgb(56, 198, 214),
        StudioId::Geo => rgb(146, 204, 82),
    }
}

pub fn studio_index(studio: StudioId) -> usize {
    STUDIO_ORDER
        .iter()
        .position(|&s| s == studio)
        .unwrap_or(0)
}

pub fn studio_by_index(index: usize) -> Option<StudioId> {
    STUDIO_ORDER.get(index).copied()
}

/// Returns `(x, y, w, h)` for the `index`-th studio tab in the top tab bar (`0..9`).
pub fn tab_rect(index: usize) -> (i32, i32, i32, i32) {
    let x = TAB_AREA_LEFT + (index as i32) * (TAB_WIDTH + TAB_GAP);
    (x, TAB_TOP, TAB_WIDTH, TAB_HEIGHT)
}

/// Hit-tests client coordinates `(x, y)` against the 9 top-bar studio tabs.
pub fn hit_test_tab(x: i32, y: i32) -> Option<StudioId> {
    for (idx, &studio) in STUDIO_ORDER.iter().enumerate() {
        let (rx, ry, rw, rh) = tab_rect(idx);
        if x >= rx && x < rx + rw && y >= ry && y < ry + rh {
            return Some(studio);
        }
    }
    None
}

/// BGRA8 top-down framebuffer suitable for Win32 `StretchDIBits` (`0xAARRGGBB`).
pub struct StudioFramebuffer {
    width: usize,
    height: usize,
    pixels: Vec<u32>,
}

impl StudioFramebuffer {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![rgb(17, 20, 27); width * height],
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    pub fn pixels_mut(&mut self) -> &mut [u32] {
        &mut self.pixels
    }

    pub fn clear(&mut self, color: u32) {
        self.pixels.fill(color);
    }

    pub fn fnv1a_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &px in &self.pixels {
            for b in px.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    }

    #[inline]
    fn put_pixel(&mut self, x: i32, y: i32, color: u32) {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            self.pixels[y as usize * self.width + x as usize] = color;
        }
    }

    #[inline]
    fn put_pixel_clipped(&mut self, x: i32, y: i32, color: u32, clip: ClipRect) {
        if x >= clip.x0 && x < clip.x1 && y >= clip.y0 && y < clip.y1 {
            self.put_pixel(x, y, color);
        }
    }

    pub fn blend_pixel(&mut self, x: i32, y: i32, color: u32, alpha: u8) {
        if x < 0 || y < 0 || (x as usize) >= self.width || (y as usize) >= self.height {
            return;
        }
        let idx = y as usize * self.width + x as usize;
        let dst = self.pixels[idx];
        let a = u32::from(alpha);
        let inv = 255 - a;
        let sr = (color >> 16) & 0xFF;
        let sg = (color >> 8) & 0xFF;
        let sb = color & 0xFF;
        let dr = (dst >> 16) & 0xFF;
        let dg = (dst >> 8) & 0xFF;
        let db = dst & 0xFF;
        let r = (sr * a + dr * inv) / 255;
        let g = (sg * a + dg * inv) / 255;
        let b = (sb * a + db * inv) / 255;
        self.pixels[idx] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(self.height as i32);
        for py in y0..y1 {
            let row = py as usize * self.width;
            for px in x0..x1 {
                self.pixels[row + px as usize] = color;
            }
        }
    }

    pub fn fill_rounded_rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let r = radius.clamp(0, w.min(h) / 2);
        let r2 = r * r;
        for dy in 0..h {
            for dx in 0..w {
                let cx = if dx < r {
                    r - dx
                } else if dx >= w - r {
                    dx - (w - r - 1)
                } else {
                    0
                };
                let cy = if dy < r {
                    r - dy
                } else if dy >= h - r {
                    dy - (h - r - 1)
                } else {
                    0
                };
                if cx * cx + cy * cy <= r2 {
                    self.put_pixel(x + dx, y + dy, color);
                }
            }
        }
    }

    pub fn stroke_rounded_rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: u32) {
        if w <= 1 || h <= 1 {
            return;
        }
        let r = radius.clamp(0, w.min(h) / 2);
        let r2_outer = r * r;
        let r_inner = (r - 1).max(0);
        let r2_inner = r_inner * r_inner;
        for dy in 0..h {
            for dx in 0..w {
                let on_edge = dx == 0 || dy == 0 || dx == w - 1 || dy == h - 1;
                let cx = if dx < r {
                    r - dx
                } else if dx >= w - r {
                    dx - (w - r - 1)
                } else {
                    0
                };
                let cy = if dy < r {
                    r - dy
                } else if dy >= h - r {
                    dy - (h - r - 1)
                } else {
                    0
                };
                let d2 = cx * cx + cy * cy;
                if cx > 0 && cy > 0 {
                    if d2 <= r2_outer && d2 >= r2_inner {
                        self.put_pixel(x + dx, y + dy, color);
                    }
                } else if on_edge {
                    self.put_pixel(x + dx, y + dy, color);
                }
            }
        }
    }

    pub fn draw_line_clipped(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32, clip: ClipRect) {
        let mut x = x0;
        let mut y = y0;
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            self.put_pixel_clipped(x, y, color, clip);
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    pub fn fill_triangle_clipped(
        &mut self,
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
        color: u32,
        clip: ClipRect,
    ) {
        let min_x = (p0.0.min(p1.0).min(p2.0).floor() as i32).max(clip.x0);
        let max_x = (p0.0.max(p1.0).max(p2.0).ceil() as i32).min(clip.x1 - 1);
        let min_y = (p0.1.min(p1.1).min(p2.1).floor() as i32).max(clip.y0);
        let max_y = (p0.1.max(p1.1).max(p2.1).ceil() as i32).min(clip.y1 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        let area = edge_fn(p0, p1, p2);
        if area.abs() < 1e-4 {
            return;
        }
        let sign = if area > 0.0 { 1.0 } else { -1.0 };
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let w0 = edge_fn(p1, p2, (fx, fy)) * sign;
                let w1 = edge_fn(p2, p0, (fx, fy)) * sign;
                let w2 = edge_fn(p0, p1, (fx, fy)) * sign;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    self.put_pixel(px, py, color);
                }
            }
        }
    }

    pub fn draw_text(&mut self, x: i32, y: i32, scale: i32, text: &str, color: u32) {
        let s = scale.max(1);
        let advance = 6 * s;
        let mut cursor_x = x;
        for ch in text.chars() {
            let glyph = glyph_5x7(ch);
            for (row, &bits) in glyph.iter().enumerate() {
                for col in 0..5 {
                    if (bits >> (4 - col)) & 1 != 0 {
                        if s == 1 {
                            self.put_pixel(cursor_x + col, y + row as i32, color);
                        } else {
                            self.fill_rect(cursor_x + col * s, y + row as i32 * s, s, s, color);
                        }
                    }
                }
            }
            cursor_x += advance;
        }
    }
}

#[derive(Clone, Copy)]
pub struct ClipRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

#[inline]
fn edge_fn(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    (c.0 - a.0) * (b.1 - a.1) - (c.1 - a.1) * (b.0 - a.0)
}

pub struct ViewportRenderState<'a> {
    pub active_studio: StudioId,
    pub active_mode: StudioMode,
    pub preset: &'a StudioPreset,
    pub asset_count: usize,
    pub core_copies: usize,
    pub mounted_modes: &'a [StudioMode],
    pub last_outcome: Option<&'a WorkflowOutcome>,
    pub orbit_yaw: f32,
    pub orbit_pitch: f32,
    pub paused: bool,
    pub frame_index: u64,
}

pub fn render_studio_frame(fb: &mut StudioFramebuffer, state: &ViewportRenderState<'_>) {
    let accent = studio_accent_color(state.active_studio);
    fb.clear(rgb(15, 18, 24));

    render_top_bar(fb, state.active_studio, accent);
    render_left_inspector(fb, state, accent);
    render_3d_viewport(fb, state, accent);
    render_bottom_legend(fb, state, accent);
}

fn render_top_bar(fb: &mut StudioFramebuffer, active_studio: StudioId, accent: u32) {
    fb.fill_rect(0, 0, fb.width() as i32, TOP_BAR_HEIGHT, rgb(22, 26, 36));
    fb.fill_rect(0, TOP_BAR_HEIGHT - 1, fb.width() as i32, 1, rgb(42, 50, 68));

    // Brand badge
    fb.fill_rounded_rect(BRAND_LEFT, 8, BRAND_WIDTH, 36, 6, rgb(32, 38, 52));
    fb.stroke_rounded_rect(BRAND_LEFT, 8, BRAND_WIDTH, 36, 6, accent);
    fb.draw_text(BRAND_LEFT + 14, 19, 2, "BROADSWORD", rgb(238, 242, 250));

    // 9 studio tabs
    for (idx, &studio) in STUDIO_ORDER.iter().enumerate() {
        let (tx, ty, tw, th) = tab_rect(idx);
        let is_active = studio == active_studio;
        let tab_accent = studio_accent_color(studio);
        let bg = if is_active { rgb(38, 46, 64) } else { rgb(26, 31, 42) };
        let border = if is_active { tab_accent } else { rgb(46, 54, 72) };
        fb.fill_rounded_rect(tx, ty, tw, th, 6, bg);
        fb.stroke_rounded_rect(tx, ty, tw, th, 6, border);
        if is_active {
            fb.fill_rect(tx + 8, ty + th - 4, tw - 16, 3, tab_accent);
        }
        let label = format!("{}:{}", idx + 1, studio_short_label(studio));
        let text_col = if is_active { rgb(248, 250, 255) } else { rgb(172, 182, 204) };
        fb.draw_text(tx + 12, ty + 11, 2, &label, text_col);
    }
}

fn render_left_inspector(fb: &mut StudioFramebuffer, state: &ViewportRenderState<'_>, accent: u32) {
    let px = 12;
    let py = 64;
    let pw = 318;
    let ph = 602;
    fb.fill_rounded_rect(px, py, pw, ph, 8, rgb(22, 27, 37));
    fb.stroke_rounded_rect(px, py, pw, ph, 8, rgb(44, 52, 70));

    // Header strip
    fb.fill_rounded_rect(px + 10, py + 10, pw - 20, 48, 6, rgb(30, 36, 50));
    fb.fill_rect(px + 10, py + 10, 4, 48, accent);
    fb.draw_text(px + 22, py + 18, 2, state.preset.title, rgb(245, 248, 255));
    let sub = format!(
        "Node {} | Mode {:?}",
        state.preset.roadmap_node, state.active_mode
    );
    fb.draw_text(px + 22, py + 40, 1, &sub, rgb(164, 178, 204));

    // Panels list
    let mut cy = py + 72;
    fb.draw_text(px + 14, cy, 1, "ACTIVE STUDIO PANELS", accent);
    cy += 16;
    for panel in state.preset.panels {
        fb.fill_rounded_rect(px + 12, cy, pw - 24, 24, 4, rgb(29, 35, 48));
        fb.fill_rect(px + 18, cy + 8, 6, 8, accent);
        fb.draw_text(px + 32, cy + 8, 1, panel, rgb(224, 232, 245));
        cy += 28;
    }

    // Core workspace card
    cy += 10;
    fb.draw_text(px + 14, cy, 1, "SHARED CORE CONTEXT", accent);
    cy += 16;
    fb.fill_rounded_rect(px + 12, cy, pw - 24, 114, 6, rgb(28, 33, 45));
    fb.stroke_rounded_rect(px + 12, cy, pw - 24, 114, 6, rgb(45, 54, 72));

    let copies_col = if state.core_copies == 0 {
        rgb(96, 224, 138)
    } else {
        rgb(245, 88, 88)
    };
    fb.draw_text(
        px + 22,
        cy + 14,
        1,
        &format!("core_copies = {}", state.core_copies),
        copies_col,
    );
    fb.draw_text(
        px + 22,
        cy + 32,
        1,
        &format!("assets in db = {}", state.asset_count),
        rgb(218, 226, 240),
    );
    fb.draw_text(
        px + 22,
        cy + 50,
        1,
        &format!("mounted panels = {}", state.mounted_modes.len()),
        rgb(218, 226, 240),
    );
    fb.draw_text(
        px + 22,
        cy + 68,
        1,
        &format!(
            "orbit yaw={:.2} pitch={:.2}",
            state.orbit_yaw, state.orbit_pitch
        ),
        rgb(174, 186, 210),
    );
    fb.draw_text(
        px + 22,
        cy + 86,
        1,
        if state.paused {
            "motion = PAUSED"
        } else {
            "motion = ORBITING"
        },
        if state.paused {
            rgb(245, 192, 74)
        } else {
            rgb(112, 212, 245)
        },
    );

    // Last workflow outcome card
    cy += 132;
    fb.draw_text(px + 14, cy, 1, "LAST WORKFLOW ARTIFACT", accent);
    cy += 16;
    fb.fill_rounded_rect(px + 12, cy, pw - 24, 112, 6, rgb(28, 33, 45));
    fb.stroke_rounded_rect(px + 12, cy, pw - 24, 112, 6, rgb(45, 54, 72));
    if let Some(out) = state.last_outcome {
        let uri_line = truncate_str(&out.artifact_uri, 42);
        fb.draw_text(px + 22, cy + 16, 1, &uri_line, rgb(236, 242, 252));
        fb.draw_text(
            px + 22,
            cy + 36,
            1,
            &format!("studio = {:?} (Node {})", out.studio, out.node),
            rgb(176, 188, 214),
        );
        fb.draw_text(
            px + 22,
            cy + 54,
            1,
            &format!("asset_version = v{}", out.asset_version),
            rgb(176, 188, 214),
        );
        fb.draw_text(
            px + 22,
            cy + 72,
            1,
            &format!("hash = 0x{:016x}", out.content_hash),
            accent,
        );
    } else {
        fb.draw_text(px + 22, cy + 20, 1, "No preset run yet.", rgb(160, 170, 190));
        fb.draw_text(px + 22, cy + 40, 1, "Press [R] to execute.", rgb(200, 210, 230));
    }

    // Done-when footer note
    let done_line1 = truncate_str(state.preset.done_when, 44);
    fb.draw_text(px + 16, py + ph - 26, 1, &done_line1, rgb(138, 152, 178));
}

fn render_bottom_legend(fb: &mut StudioFramebuffer, state: &ViewportRenderState<'_>, accent: u32) {
    let lx = 12;
    let ly = 674;
    let lw = 1256;
    let lh = 36;
    fb.fill_rounded_rect(lx, ly, lw, lh, 6, rgb(22, 26, 36));
    fb.stroke_rounded_rect(lx, ly, lw, lh, 6, rgb(42, 50, 68));
    fb.draw_text(
        lx + 16,
        ly + 14,
        1,
        "[1-9] Switch Studio   [Click Tab] Select   [Drag / Arrows] Orbit Camera   [R] Execute Preset   [Space] Pause/Resume   [Esc] Exit",
        rgb(192, 204, 224),
    );
    let badge = format!("FRAME {:04}", state.frame_index);
    fb.draw_text(lx + lw - 96, ly + 14, 1, &badge, accent);
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

// ============================================================================
// Software 3D Renderer (Lit Flat-Shaded + Wireframe Studio Scenes)
// ============================================================================

#[derive(Clone, Copy)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

impl Vec3 {
    const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }

    fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    fn normalize(self) -> Self {
        let len = (self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        if len > 1e-6 {
            Self::new(self.x / len, self.y / len, self.z / len)
        } else {
            Self::new(0.0, 1.0, 0.0)
        }
    }

    fn rotate_y(self, angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::new(self.x * c + self.z * s, self.y, -self.x * s + self.z * c)
    }

    fn rotate_x(self, angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::new(self.x, self.y * c - self.z * s, self.y * s + self.z * c)
    }
}

#[derive(Clone, Copy)]
struct Tri3D {
    v: [Vec3; 3],
    base_color: u32,
    edge_color: u32,
}

fn render_3d_viewport(fb: &mut StudioFramebuffer, state: &ViewportRenderState<'_>, accent: u32) {
    let vx = 342;
    let vy = 64;
    let vw = 926;
    let vh = 602;

    fb.fill_rounded_rect(vx, vy, vw, vh, 8, rgb(13, 16, 22));
    fb.stroke_rounded_rect(vx, vy, vw, vh, 8, rgb(44, 52, 70));

    let clip = ClipRect {
        x0: vx + 2,
        y0: vy + 32,
        x1: vx + vw - 2,
        y1: vy + vh - 2,
    };

    // Header bar inside viewport
    fb.fill_rect(vx + 2, vy + 2, vw - 4, 28, rgb(20, 25, 34));
    fb.fill_rect(vx + 2, vy + 30, vw - 4, 1, rgb(36, 44, 60));
    fb.draw_text(
        vx + 14,
        vy + 12,
        1,
        &format!("3D VIEWPORT // {}", state.preset.title.to_ascii_uppercase()),
        accent,
    );
    fb.draw_text(
        vx + vw - 200,
        vy + 12,
        1,
        &format!("MODE: {:?} | YAW {:.2}", state.active_mode, state.orbit_yaw),
        rgb(174, 186, 210),
    );

    let cx = vx as f32 + vw as f32 * 0.5;
    let cy = vy as f32 + vh as f32 * 0.52;
    let fov = 560.0_f32;
    let cam_dist = 5.4_f32;

    let transform = |p: Vec3| -> Vec3 { p.rotate_y(state.orbit_yaw).rotate_x(state.orbit_pitch) };
    let project = |p: Vec3| -> Option<(f32, f32, f32)> {
        let z_cam = cam_dist - p.z;
        if z_cam <= 0.4 {
            return None;
        }
        let inv = fov / z_cam;
        Some((cx + p.x * inv, cy - p.y * inv, z_cam))
    };

    // Floor perspective grid at y = -1.25
    let grid_col = rgb(28, 35, 48);
    let axis_col = scale_color(accent, 0.55);
    for i in -5..=5 {
        let f = i as f32 * 0.45;
        let col = if i == 0 { axis_col } else { grid_col };
        let a = transform(Vec3::new(f, -1.25, -2.25));
        let b = transform(Vec3::new(f, -1.25, 2.25));
        if let (Some(pa), Some(pb)) = (project(a), project(b)) {
            fb.draw_line_clipped(pa.0 as i32, pa.1 as i32, pb.0 as i32, pb.1 as i32, col, clip);
        }
        let c = transform(Vec3::new(-2.25, -1.25, f));
        let d = transform(Vec3::new(2.25, -1.25, f));
        if let (Some(pc), Some(pd)) = (project(c), project(d)) {
            fb.draw_line_clipped(pc.0 as i32, pc.1 as i32, pd.0 as i32, pd.1 as i32, col, clip);
        }
    }

    let mut tris = Vec::with_capacity(128);
    build_studio_scene(state.active_studio, accent, &mut tris);

    let key_light = Vec3::new(0.55, 0.78, 0.65).normalize();
    let rim_light = Vec3::new(-0.7, 0.35, -0.5).normalize();

    struct ProjectedTri {
        p: [(f32, f32); 3],
        depth: f32,
        fill_col: u32,
        edge_col: u32,
    }

    let mut draw_list = Vec::with_capacity(tris.len());
    for tri in tris {
        let tv0 = transform(tri.v[0]);
        let tv1 = transform(tri.v[1]);
        let tv2 = transform(tri.v[2]);
        let normal = tv1.sub(tv0).cross(tv2.sub(tv0)).normalize();
        // Backface cull in view space (camera looks toward -Z from +Z)
        let view_dir = Vec3::new(-tv0.x, -tv0.y, cam_dist - tv0.z).normalize();
        if normal.dot(view_dir) <= -0.05 {
            continue;
        }
        let (Some(p0), Some(p1), Some(p2)) = (project(tv0), project(tv1), project(tv2)) else {
            continue;
        };
        let diff_key = normal.dot(key_light).max(0.0);
        let diff_rim = normal.dot(rim_light).max(0.0) * 0.30;
        let intensity = (0.28 + diff_key * 0.72 + diff_rim).clamp(0.20, 1.15);
        let fill_col = scale_color(tri.base_color, intensity);
        let depth = (p0.2 + p1.2 + p2.2) / 3.0;
        draw_list.push(ProjectedTri {
            p: [(p0.0, p0.1), (p1.0, p1.1), (p2.0, p2.1)],
            depth,
            fill_col,
            edge_col: tri.edge_color,
        });
    }

    // Painter's algorithm: farthest first
    draw_list.sort_by(|a, b| b.depth.total_cmp(&a.depth));
    for item in draw_list {
        fb.fill_triangle_clipped(item.p[0], item.p[1], item.p[2], item.fill_col, clip);
        fb.draw_line_clipped(
            item.p[0].0 as i32,
            item.p[0].1 as i32,
            item.p[1].0 as i32,
            item.p[1].1 as i32,
            item.edge_col,
            clip,
        );
        fb.draw_line_clipped(
            item.p[1].0 as i32,
            item.p[1].1 as i32,
            item.p[2].0 as i32,
            item.p[2].1 as i32,
            item.edge_col,
            clip,
        );
        fb.draw_line_clipped(
            item.p[2].0 as i32,
            item.p[2].1 as i32,
            item.p[0].0 as i32,
            item.p[0].1 as i32,
            item.edge_col,
            clip,
        );
    }
}

fn scale_color(color: u32, factor: f32) -> u32 {
    let r = (((color >> 16) & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u8;
    let g = (((color >> 8) & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u8;
    let b = ((color & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u8;
    rgb(r, g, b)
}

fn push_quad(tris: &mut Vec<Tri3D>, a: Vec3, b: Vec3, c: Vec3, d: Vec3, base: u32, edge: u32) {
    tris.push(Tri3D {
        v: [a, b, c],
        base_color: base,
        edge_color: edge,
    });
    tris.push(Tri3D {
        v: [a, c, d],
        base_color: base,
        edge_color: edge,
    });
}

fn push_box(tris: &mut Vec<Tri3D>, center: Vec3, half: Vec3, base: u32, edge: u32) {
    let x0 = center.x - half.x;
    let x1 = center.x + half.x;
    let y0 = center.y - half.y;
    let y1 = center.y + half.y;
    let z0 = center.z - half.z;
    let z1 = center.z + half.z;

    let p000 = Vec3::new(x0, y0, z0);
    let p100 = Vec3::new(x1, y0, z0);
    let p110 = Vec3::new(x1, y1, z0);
    let p010 = Vec3::new(x0, y1, z0);
    let p001 = Vec3::new(x0, y0, z1);
    let p101 = Vec3::new(x1, y0, z1);
    let p111 = Vec3::new(x1, y1, z1);
    let p011 = Vec3::new(x0, y1, z1);

    push_quad(tris, p001, p101, p111, p011, base, edge); // +Z front
    push_quad(tris, p100, p000, p010, p110, base, edge); // -Z back
    push_quad(tris, p101, p100, p110, p111, base, edge); // +X right
    push_quad(tris, p000, p001, p011, p010, base, edge); // -X left
    push_quad(tris, p011, p111, p110, p010, base, edge); // +Y top
    push_quad(tris, p000, p100, p101, p001, base, edge); // -Y bottom
}

fn push_octahedron(tris: &mut Vec<Tri3D>, center: Vec3, radius: f32, base: u32, edge: u32) {
    let top = Vec3::new(center.x, center.y + radius, center.z);
    let bot = Vec3::new(center.x, center.y - radius, center.z);
    let px = Vec3::new(center.x + radius, center.y, center.z);
    let nx = Vec3::new(center.x - radius, center.y, center.z);
    let pz = Vec3::new(center.x, center.y, center.z + radius);
    let nz = Vec3::new(center.x, center.y, center.z - radius);

    let faces = [
        [pz, px, top],
        [px, nz, top],
        [nz, nx, top],
        [nx, pz, top],
        [px, pz, bot],
        [nz, px, bot],
        [nx, nz, bot],
        [pz, nx, bot],
    ];
    for v in faces {
        tris.push(Tri3D {
            v,
            base_color: base,
            edge_color: edge,
        });
    }
}

fn push_prism(
    tris: &mut Vec<Tri3D>,
    center: Vec3,
    radius: f32,
    half_h: f32,
    sides: usize,
    base: u32,
    edge: u32,
) {
    let top_c = Vec3::new(center.x, center.y + half_h, center.z);
    let bot_c = Vec3::new(center.x, center.y - half_h, center.z);
    for i in 0..sides {
        let a0 = (i as f32 / sides as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / sides as f32) * std::f32::consts::TAU;
        let t0 = Vec3::new(center.x + radius * a0.cos(), center.y + half_h, center.z + radius * a0.sin());
        let t1 = Vec3::new(center.x + radius * a1.cos(), center.y + half_h, center.z + radius * a1.sin());
        let b0 = Vec3::new(center.x + radius * a0.cos(), center.y - half_h, center.z + radius * a0.sin());
        let b1 = Vec3::new(center.x + radius * a1.cos(), center.y - half_h, center.z + radius * a1.sin());
        push_quad(tris, b0, b1, t1, t0, base, edge);
        tris.push(Tri3D {
            v: [top_c, t1, t0],
            base_color: base,
            edge_color: edge,
        });
        tris.push(Tri3D {
            v: [bot_c, b0, b1],
            base_color: base,
            edge_color: edge,
        });
    }
}

fn build_studio_scene(studio: StudioId, accent: u32, tris: &mut Vec<Tri3D>) {
    let wire = scale_color(accent, 1.15);
    match studio {
        StudioId::Dcc => {
            // Character rig mannequin + turntable pedestal
            push_prism(tris, Vec3::new(0.0, -1.05, 0.0), 1.05, 0.14, 12, rgb(74, 82, 98), wire);
            push_box(tris, Vec3::new(0.0, -0.15, 0.0), Vec3::new(0.42, 0.52, 0.24), accent, rgb(255, 220, 190));
            push_octahedron(tris, Vec3::new(0.0, 0.85, 0.0), 0.36, rgb(245, 180, 120), wire);
            push_box(tris, Vec3::new(-0.68, 0.02, 0.0), Vec3::new(0.14, 0.44, 0.14), rgb(210, 110, 56), wire);
            push_box(tris, Vec3::new(0.68, 0.02, 0.0), Vec3::new(0.14, 0.44, 0.14), rgb(210, 110, 56), wire);
            push_box(tris, Vec3::new(-0.22, -0.78, 0.0), Vec3::new(0.14, 0.24, 0.16), rgb(168, 92, 52), wire);
            push_box(tris, Vec3::new(0.22, -0.78, 0.0), Vec3::new(0.14, 0.24, 0.16), rgb(168, 92, 52), wire);
        }
        StudioId::ImageTexture => {
            // PBR material shader ball + swatch cards
            push_octahedron(tris, Vec3::new(0.0, 0.15, 0.0), 0.92, accent, rgb(255, 210, 232));
            push_prism(tris, Vec3::new(0.0, -0.95, 0.0), 0.72, 0.12, 10, rgb(92, 74, 112), wire);
            push_box(tris, Vec3::new(-1.25, -0.2, 0.35), Vec3::new(0.24, 0.55, 0.05), rgb(240, 175, 88), wire);
            push_box(tris, Vec3::new(1.25, -0.2, -0.35), Vec3::new(0.24, 0.55, 0.05), rgb(88, 196, 240), wire);
        }
        StudioId::Cad => {
            // Parametric machined motor-mount bracket
            push_box(tris, Vec3::new(0.0, -0.75, 0.0), Vec3::new(1.25, 0.16, 0.85), rgb(118, 152, 192), wire);
            push_box(tris, Vec3::new(-0.62, 0.05, 0.0), Vec3::new(0.22, 0.68, 0.65), accent, rgb(210, 238, 255));
            push_prism(tris, Vec3::new(0.45, -0.20, 0.0), 0.45, 0.42, 10, rgb(92, 134, 178), wire);
            push_box(tris, Vec3::new(0.0, -0.30, -0.45), Vec3::new(0.55, 0.32, 0.10), rgb(78, 116, 158), wire);
        }
        StudioId::Media => {
            // Cinema frame + NLE timeline bars
            push_box(tris, Vec3::new(0.0, 0.30, 0.0), Vec3::new(1.20, 0.68, 0.10), accent, rgb(242, 224, 255));
            push_box(tris, Vec3::new(-0.55, -0.62, 0.30), Vec3::new(0.55, 0.12, 0.14), rgb(230, 108, 142), wire);
            push_box(tris, Vec3::new(0.25, -0.62, 0.30), Vec3::new(0.75, 0.12, 0.14), rgb(96, 188, 240), wire);
            push_box(tris, Vec3::new(0.0, -0.92, 0.30), Vec3::new(1.15, 0.10, 0.14), rgb(110, 214, 158), wire);
        }
        StudioId::Audio => {
            // 7-band 3D spectrum analyzer + studio monitor
            let heights = [0.35, 0.65, 0.95, 0.78, 1.05, 0.58, 0.42];
            for (i, &h) in heights.iter().enumerate() {
                let x = (i as f32 - 3.0) * 0.38;
                let col = if i % 2 == 0 { accent } else { rgb(98, 224, 238) };
                push_box(tris, Vec3::new(x, -0.95 + h, 0.0), Vec3::new(0.13, h, 0.18), col, rgb(225, 255, 245));
            }
            push_box(tris, Vec3::new(0.0, -1.06, 0.0), Vec3::new(1.45, 0.10, 0.45), rgb(54, 68, 82), wire);
        }
        StudioId::SimAnalysis => {
            // Cantilever beam with FEM stress gradient (blue -> yellow -> red)
            let stress_cols = [
                rgb(235, 76, 68),
                rgb(242, 148, 62),
                rgb(232, 206, 68),
                rgb(94, 198, 134),
                rgb(72, 148, 232),
            ];
            push_box(tris, Vec3::new(-1.18, -0.15, 0.0), Vec3::new(0.24, 0.85, 0.62), rgb(88, 96, 114), wire);
            for (i, &col) in stress_cols.iter().enumerate() {
                let x = -0.72 + i as f32 * 0.46;
                let bend_y = -0.02 * (i as f32) * (i as f32);
                push_box(tris, Vec3::new(x, 0.10 + bend_y, 0.0), Vec3::new(0.21, 0.24, 0.26), col, rgb(255, 245, 210));
            }
        }
        StudioId::DevSelfHost => {
            // Core hub + orbiting group module nodes
            push_octahedron(tris, Vec3::new(0.0, 0.0, 0.0), 0.52, accent, rgb(220, 255, 224));
            for i in 0..6 {
                let a = (i as f32 / 6.0) * std::f32::consts::TAU;
                let x = a.cos() * 1.15;
                let z = a.sin() * 1.15;
                let y = ((i % 2) as f32 - 0.5) * 0.55;
                push_box(tris, Vec3::new(x, y, z), Vec3::new(0.20, 0.20, 0.20), rgb(78, 168, 224), wire);
            }
        }
        StudioId::Eda => {
            // 4-layer PCB board with QFP IC, header pins, and capacitors
            push_box(tris, Vec3::new(0.0, -0.35, 0.0), Vec3::new(1.35, 0.08, 0.92), rgb(24, 108, 78), wire);
            push_box(tris, Vec3::new(0.0, -0.16, 0.0), Vec3::new(0.42, 0.11, 0.42), rgb(38, 44, 54), accent);
            push_prism(tris, Vec3::new(-0.82, -0.05, -0.38), 0.16, 0.22, 8, accent, rgb(210, 252, 255));
            push_prism(tris, Vec3::new(-0.82, -0.05, 0.38), 0.16, 0.22, 8, accent, rgb(210, 252, 255));
            for i in 0..4 {
                push_box(
                    tris,
                    Vec3::new(0.86, -0.16, -0.45 + i as f32 * 0.30),
                    Vec3::new(0.10, 0.12, 0.07),
                    rgb(228, 188, 68),
                    wire,
                );
            }
        }
        StudioId::Geo => {
            // 3D stepped DEM elevation terrain mesh
            let grid_n = 5_usize;
            let step = 0.44_f32;
            let origin = -((grid_n as f32) * step) * 0.5;
            let elev = |gx: usize, gz: usize| -> f32 {
                let dx = gx as f32 - 2.2;
                let dz = gz as f32 - 2.2;
                let peak = (-(dx * dx + dz * dz) * 0.28).exp() * 1.15;
                -0.65 + peak + ((gx as f32 * 0.9).sin() * 0.12)
            };
            for gz in 0..grid_n {
                for gx in 0..grid_n {
                    let x0 = origin + gx as f32 * step;
                    let x1 = x0 + step;
                    let z0 = origin + gz as f32 * step;
                    let z1 = z0 + step;
                    let p00 = Vec3::new(x0, elev(gx, gz), z0);
                    let p10 = Vec3::new(x1, elev(gx + 1, gz), z0);
                    let p11 = Vec3::new(x1, elev(gx + 1, gz + 1), z1);
                    let p01 = Vec3::new(x0, elev(gx, gz + 1), z1);
                    let avg_h = (p00.y + p10.y + p11.y + p01.y) * 0.25;
                    let col = if avg_h > 0.15 {
                        rgb(218, 224, 210)
                    } else if avg_h > -0.20 {
                        accent
                    } else {
                        rgb(58, 128, 168)
                    };
                    push_quad(tris, p00, p01, p11, p10, col, rgb(220, 245, 195));
                }
            }
        }
    }
}

// ============================================================================
// Crisp 5x7 Bitmap Font (ASCII 32..=126)
// ============================================================================

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x00, 0x00, 0x04],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '$' => [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '\'' => [0x04, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ':' => [0x00, 0x00, 0x04, 0x00, 0x04, 0x00, 0x00],
        ';' => [0x00, 0x00, 0x04, 0x00, 0x04, 0x04, 0x08],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        '\\' => [0x10, 0x10, 0x08, 0x04, 0x02, 0x01, 0x01],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '^' => [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '`' => [0x08, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
        'a' => [0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F],
        'b' => [0x10, 0x10, 0x16, 0x19, 0x11, 0x11, 0x1E],
        'c' => [0x00, 0x00, 0x0E, 0x10, 0x10, 0x11, 0x0E],
        'd' => [0x01, 0x01, 0x0D, 0x13, 0x11, 0x11, 0x0F],
        'e' => [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E],
        'f' => [0x06, 0x09, 0x08, 0x1C, 0x08, 0x08, 0x08],
        'g' => [0x00, 0x00, 0x0F, 0x11, 0x0F, 0x01, 0x0E],
        'h' => [0x10, 0x10, 0x16, 0x19, 0x11, 0x11, 0x11],
        'i' => [0x04, 0x00, 0x0C, 0x04, 0x04, 0x04, 0x0E],
        'j' => [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0C],
        'k' => [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12],
        'l' => [0x0C, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'm' => [0x00, 0x00, 0x1A, 0x15, 0x15, 0x11, 0x11],
        'n' => [0x00, 0x00, 0x16, 0x19, 0x11, 0x11, 0x11],
        'o' => [0x00, 0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E],
        'p' => [0x00, 0x00, 0x1E, 0x11, 0x1E, 0x10, 0x10],
        'q' => [0x00, 0x00, 0x0D, 0x13, 0x0F, 0x01, 0x01],
        'r' => [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10],
        's' => [0x00, 0x00, 0x0E, 0x10, 0x0E, 0x01, 0x1E],
        't' => [0x08, 0x08, 0x1C, 0x08, 0x08, 0x09, 0x06],
        'u' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D],
        'v' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'w' => [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0A],
        'x' => [0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11],
        'y' => [0x00, 0x00, 0x11, 0x11, 0x0F, 0x01, 0x0E],
        'z' => [0x00, 0x00, 0x1F, 0x02, 0x04, 0x08, 0x1F],
        '{' => [0x02, 0x04, 0x04, 0x08, 0x04, 0x04, 0x02],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '}' => [0x08, 0x04, 0x04, 0x02, 0x04, 0x04, 0x08],
        '~' => [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}
