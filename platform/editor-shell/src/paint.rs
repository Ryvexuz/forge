//! Software RGBA8 framebuffer painter for [`DrawList`].

use crate::atlas::Atlas;
use crate::dock::Rect;
use crate::protocol::{DrawCmd, DrawList};
use crate::theme::Theme;

#[derive(Debug, Clone)]
pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Framebuffer {
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        Self {
            width,
            height,
            pixels: vec![0; len],
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if self.width == width && self.height == height {
            return;
        }
        self.width = width;
        self.height = height;
        let len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        self.pixels.resize(len, 0);
    }

    pub fn clear(&mut self, rgba: u32) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        let color = rgba.to_be_bytes();
        let row_bytes = (self.width as usize) * 4;
        if self.pixels.len() < row_bytes {
            return;
        }
        {
            let first_row = &mut self.pixels[..row_bytes];
            for px in first_row.as_chunks_mut::<4>().0 {
                *px = color;
            }
        }
        let (first_row, rest) = self.pixels.split_at_mut(row_bytes);
        for row in rest.chunks_exact_mut(row_bytes) {
            row.copy_from_slice(first_row);
        }
    }

    /// FNV-1a 64-bit hash over all framebuffer bytes.
    pub fn hash_fnv1a64(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in &self.pixels {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }
}

pub fn paint(list: &DrawList, atlas: &Atlas, _theme: &Theme, fb: &mut Framebuffer) {
    let full = Rect {
        x: 0,
        y: 0,
        w: fb.width as i32,
        h: fb.height as i32,
    };
    let mut clip_stack = vec![full];

    for cmd in &list.commands {
        let clip = *clip_stack.last().unwrap_or(&full);
        match cmd {
            DrawCmd::ClipPush { x, y, w, h } => {
                let next = intersect(clip, Rect { x: *x, y: *y, w: *w, h: *h });
                clip_stack.push(next);
            }
            DrawCmd::ClipPop => {
                if clip_stack.len() > 1 {
                    clip_stack.pop();
                }
            }
            DrawCmd::Rect { x, y, w, h, rgba } => {
                fill_rect(fb, clip, Rect { x: *x, y: *y, w: *w, h: *h }, *rgba);
            }
            DrawCmd::Line { x0, y0, x1, y1, rgba } => {
                draw_line(fb, clip, *x0, *y0, *x1, *y1, *rgba);
            }
            DrawCmd::Glyphs { x, y, rgba, cells } => {
                draw_glyphs(fb, atlas, clip, *x, *y, *rgba, cells);
            }
            DrawCmd::Image {
                x,
                y,
                w,
                h,
                rgba_bytes,
            } => {
                draw_image(fb, clip, *x, *y, *w, *h, rgba_bytes);
            }
        }
    }
}

#[inline]
fn intersect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(0),
        h: (y1 - y0).max(0),
    }
}

pub fn fill_rect(fb: &mut Framebuffer, clip: Rect, rect: Rect, rgba: u32) {
    let r = intersect(clip, rect);
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let color = rgba.to_be_bytes();
    let alpha = color[3];
    if alpha == 0 {
        return;
    }
    let stride = (fb.width as usize) * 4;
    let x0 = r.x as usize;
    let x1 = (r.x + r.w) as usize;
    let span_bytes = (x1 - x0) * 4;

    if alpha == 255 {
        let first_y = r.y as usize;
        let first_start = first_y * stride + x0 * 4;
        for px in fb.pixels[first_start..first_start + span_bytes]
            .as_chunks_mut::<4>()
            .0
        {
            *px = color;
        }
        let (head, tail) = fb.pixels.split_at_mut(first_start + span_bytes);
        let src = &head[first_start..];
        let mut cur_offset = stride - span_bytes;
        for _ in 1..r.h {
            if cur_offset + span_bytes > tail.len() {
                break;
            }
            tail[cur_offset..cur_offset + span_bytes].copy_from_slice(src);
            cur_offset += stride;
        }
    } else {
        let a = alpha as u32;
        let inv = 255 - a;
        for y in r.y..(r.y + r.h) {
            let row_start = (y as usize) * stride + x0 * 4;
            for px in fb.pixels[row_start..row_start + span_bytes]
                .as_chunks_mut::<4>()
                .0
            {
                px[0] = ((px[0] as u32 * inv + color[0] as u32 * a) / 255) as u8;
                px[1] = ((px[1] as u32 * inv + color[1] as u32 * a) / 255) as u8;
                px[2] = ((px[2] as u32 * inv + color[2] as u32 * a) / 255) as u8;
                px[3] = 255;
            }
        }
    }
}

#[inline]
fn blend_pixel(fb: &mut Framebuffer, clip: Rect, x: i32, y: i32, color: [u8; 4]) {
    if !clip.contains(x, y) {
        return;
    }
    let idx = ((y as usize) * (fb.width as usize) + (x as usize)) * 4;
    if idx + 4 > fb.pixels.len() {
        return;
    }
    let a = color[3] as u32;
    if a == 255 {
        fb.pixels[idx..idx + 4].copy_from_slice(&color);
    } else if a > 0 {
        let inv = 255 - a;
        let px = &mut fb.pixels[idx..idx + 4];
        px[0] = ((px[0] as u32 * inv + color[0] as u32 * a) / 255) as u8;
        px[1] = ((px[1] as u32 * inv + color[1] as u32 * a) / 255) as u8;
        px[2] = ((px[2] as u32 * inv + color[2] as u32 * a) / 255) as u8;
        px[3] = 255;
    }
}

pub fn draw_line(
    fb: &mut Framebuffer,
    clip: Rect,
    mut x0: i32,
    mut y0: i32,
    x1: i32,
    y1: i32,
    rgba: u32,
) {
    if clip.w <= 0 || clip.h <= 0 {
        return;
    }
    let color = rgba.to_be_bytes();
    if color[3] == 0 {
        return;
    }
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    let max_steps = (dx.max(-dy)).min(8192) + 1;
    for _ in 0..max_steps {
        blend_pixel(fb, clip, x0, y0, color);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            if x0 == x1 {
                break;
            }
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            if y0 == y1 {
                break;
            }
            err += dx;
            y0 += sy;
        }
    }
}

fn draw_glyphs(
    fb: &mut Framebuffer,
    atlas: &Atlas,
    clip: Rect,
    x: i32,
    y: i32,
    rgba: u32,
    cells: &[u8],
) {
    if clip.w <= 0 || clip.h <= 0 {
        return;
    }
    let cw = atlas.cell_w as i32;
    let ch = atlas.cell_h as i32;
    if y + ch <= clip.y || y >= clip.y + clip.h {
        return;
    }
    let color = rgba.to_be_bytes();
    let fg_a = color[3] as u32;
    if fg_a == 0 {
        return;
    }

    let ly_start = (clip.y - y).max(0);
    let ly_end = (clip.y + clip.h - y).min(ch);
    let fb_stride = (fb.width as usize) * 4;
    let atlas_stride = atlas.width as usize;
    let first = atlas.first_char;
    let end = first.saturating_add(atlas.count);

    let mut cx = x;
    for &b in cells {
        if cx >= clip.x + clip.w {
            break;
        }
        if cx + cw > clip.x && b >= first && b < end {
            let glyph_idx = (b - first) as u32;
            let gx = (glyph_idx % atlas.cols) * atlas.cell_w;
            let gy = (glyph_idx / atlas.cols) * atlas.cell_h;
            let lx_start = (clip.x - cx).max(0);
            let lx_end = (clip.x + clip.w - cx).min(cw);

            for ly in ly_start..ly_end {
                let dst_y = (y + ly) as usize;
                let src_y = gy as usize + ly as usize;
                let src_row = &atlas.pixels[src_y * atlas_stride..];
                let dst_row = &mut fb.pixels[dst_y * fb_stride..];
                for lx in lx_start..lx_end {
                    let cov = src_row[gx as usize + lx as usize] as u32;
                    if cov == 0 {
                        continue;
                    }
                    let dst_idx = (cx + lx) as usize * 4;
                    let a = (cov * fg_a) / 255;
                    if a == 255 {
                        dst_row[dst_idx..dst_idx + 4].copy_from_slice(&color);
                    } else if a > 0 {
                        let inv = 255 - a;
                        let px = &mut dst_row[dst_idx..dst_idx + 4];
                        px[0] = ((px[0] as u32 * inv + color[0] as u32 * a) / 255) as u8;
                        px[1] = ((px[1] as u32 * inv + color[1] as u32 * a) / 255) as u8;
                        px[2] = ((px[2] as u32 * inv + color[2] as u32 * a) / 255) as u8;
                        px[3] = 255;
                    }
                }
            }
        }
        cx += cw;
    }
}

fn draw_image(
    fb: &mut Framebuffer,
    clip: Rect,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    rgba_bytes: &[u8],
) {
    let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if rgba_bytes.len() != expected {
        return;
    }
    let img_rect = Rect {
        x,
        y,
        w: w as i32,
        h: h as i32,
    };
    let vis = intersect(clip, img_rect);
    if vis.w <= 0 || vis.h <= 0 {
        return;
    }
    let fb_stride = (fb.width as usize) * 4;
    let src_stride = (w as usize) * 4;
    for dy in vis.y..(vis.y + vis.h) {
        let sy = (dy - y) as usize;
        for dx in vis.x..(vis.x + vis.w) {
            let sx = (dx - x) as usize;
            let s_idx = sy * src_stride + sx * 4;
            let d_idx = (dy as usize) * fb_stride + (dx as usize) * 4;
            let color = [
                rgba_bytes[s_idx],
                rgba_bytes[s_idx + 1],
                rgba_bytes[s_idx + 2],
                rgba_bytes[s_idx + 3],
            ];
            let a = color[3] as u32;
            if a == 255 {
                fb.pixels[d_idx..d_idx + 4].copy_from_slice(&color);
            } else if a > 0 {
                let inv = 255 - a;
                let px = &mut fb.pixels[d_idx..d_idx + 4];
                px[0] = ((px[0] as u32 * inv + color[0] as u32 * a) / 255) as u8;
                px[1] = ((px[1] as u32 * inv + color[1] as u32 * a) / 255) as u8;
                px[2] = ((px[2] as u32 * inv + color[2] as u32 * a) / 255) as u8;
                px[3] = 255;
            }
        }
    }
}
