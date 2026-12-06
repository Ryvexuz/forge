//! Frame loop, microsecond clocks (`FakeClock`, `RealClock`), and latency percentiles.

use crate::atlas::Atlas;
use crate::dock::{PanelId, Rect};
use crate::mode::Workspace;
use crate::paint::{self, Framebuffer};
use crate::panel::placeholder_draw_list;
use crate::protocol::{DrawCmd, DrawList, PanelInputMsg};
use crate::services::CoreAccess;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

pub trait Clock {
    fn now_us(&self) -> u64;
}

pub struct FakeClock {
    us: AtomicU64,
}

impl FakeClock {
    pub fn new(initial_us: u64) -> Self {
        Self {
            us: AtomicU64::new(initial_us),
        }
    }

    pub fn advance(&self, delta_us: u64) {
        self.us.fetch_add(delta_us, Ordering::Relaxed);
    }
}

impl Clock for FakeClock {
    fn now_us(&self) -> u64 {
        self.us.load(Ordering::Relaxed)
    }
}

pub struct RealClock {
    origin: Instant,
}

impl Default for RealClock {
    fn default() -> Self {
        Self::new()
    }
}

impl RealClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Clock for RealClock {
    fn now_us(&self) -> u64 {
        self.origin.elapsed().as_micros() as u64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStats {
    pub count: usize,
    pub p50_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

#[derive(Default)]
pub struct FrameRecorder {
    samples_us: Vec<u64>,
}

impl FrameRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, elapsed_us: u64) {
        self.samples_us.push(elapsed_us);
    }

    pub fn samples(&self) -> &[u64] {
        &self.samples_us
    }

    pub fn stats(&self) -> Option<FrameStats> {
        if self.samples_us.is_empty() {
            return None;
        }
        let mut sorted = self.samples_us.clone();
        sorted.sort_unstable();
        let n = sorted.len();
        let idx_p50 = (n * 50).div_ceil(100).saturating_sub(1).min(n - 1);
        let idx_p99 = (n * 99).div_ceil(100).saturating_sub(1).min(n - 1);
        Some(FrameStats {
            count: n,
            p50_us: sorted[idx_p50],
            p99_us: sorted[idx_p99],
            max_us: sorted[n - 1],
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameReport {
    pub frame_us: u64,
    pub panels_painted: usize,
    pub dormant_panels: usize,
    pub failed_panels: usize,
}

/// Execute one complete frame: input dispatch, dock rects, provider draws, and software paint.
pub fn run_frame(
    ws: &mut Workspace,
    core: &mut dyn CoreAccess,
    atlas: &Atlas,
    fb: &mut Framebuffer,
    clock: &dyn Clock,
    inputs: &[(Option<PanelId>, PanelInputMsg)],
) -> Result<FrameReport, String> {
    let t0 = clock.now_us();

    let w = fb.width as i32;
    let h = fb.height as i32;
    let rects = ws
        .layout
        .active_tree()
        .ok_or_else(|| format!("missing perspective for mode '{}'", ws.layout.active_mode))?
        .rects(w, h)
        .map_err(|e| e.to_string())?;

    // Dispatch input events to targeted panel (or first panel when target is None).
    if !inputs.is_empty() && !rects.is_empty() {
        let default_target = rects[0].0;
        let active_tree = ws
            .layout
            .active_tree()
            .ok_or_else(|| format!("missing perspective for mode '{}'", ws.layout.active_mode))?;
        for (target_opt, msg) in inputs {
            let pid = target_opt.unwrap_or(default_target);
            if let Some(slot) = active_tree.find_panel(pid) {
                if let Some(provider) = ws.providers.get_mut(&slot.kind) {
                    if let Ok(outputs) = provider.safe_on_input(pid, msg) {
                        for out in outputs {
                            if let crate::protocol::PanelOutputMsg::ApplyEdits(edits) = out {
                                let _ = core.apply_checked(&edits);
                            }
                        }
                    }
                }
            }
        }
    }

    fb.clear(ws.theme.bg);

    let mut panels_painted = 0usize;
    let mut dormant_panels = 0usize;
    let mut failed_panels = 0usize;

    let hdr_h = ws.theme.header_height.clamp(16, 24);
    let bw = ws.theme.border_width.max(1);

    for (pid, rect) in &rects {
        let slot_kind = ws
            .layout
            .active_tree()
            .and_then(|t| t.find_panel(*pid))
            .map(|s| s.kind.clone())
            .unwrap_or_default();

        let content_rect = Rect {
            x: rect.x + bw,
            y: rect.y + hdr_h,
            w: (rect.w - 2 * bw).max(0),
            h: (rect.h - hdr_h - bw).max(0),
        };

        let mut frame_list = DrawList {
            commands: Vec::with_capacity(8),
        };
        frame_list.commands.push(DrawCmd::ClipPush {
            x: rect.x,
            y: rect.y,
            w: rect.w,
            h: rect.h,
        });
        frame_list.commands.push(DrawCmd::Rect {
            x: rect.x,
            y: rect.y,
            w: rect.w,
            h: rect.h,
            rgba: ws.theme.border,
        });
        frame_list.commands.push(DrawCmd::Rect {
            x: rect.x + bw,
            y: rect.y + bw,
            w: (rect.w - 2 * bw).max(0),
            h: (hdr_h - bw).max(0),
            rgba: ws.theme.header_bg,
        });
        frame_list.commands.push(DrawCmd::Glyphs {
            x: rect.x + ws.theme.tab_padding,
            y: rect.y + ((hdr_h - ws.theme.font_cell_h).max(0) / 2),
            rgba: ws.theme.text,
            cells: slot_kind.as_bytes().to_vec(),
        });

        if let Some(provider) = ws.providers.get_mut(&slot_kind) {
            if provider.is_disabled() {
                failed_panels += 1;
                let reason = provider
                    .disabled_reason
                    .as_deref()
                    .unwrap_or("disabled");
                let ph = placeholder_draw_list(
                    content_rect,
                    ws.theme.error_bg,
                    ws.theme.text,
                    &format!("FAILED {}: {}", provider.owner, reason),
                );
                frame_list.commands.extend(ph.commands);
            } else {
                match provider.safe_draw(*pid, core, content_rect) {
                    Ok(dl) => {
                        panels_painted += 1;
                        frame_list.commands.push(DrawCmd::Rect {
                            x: content_rect.x,
                            y: content_rect.y,
                            w: content_rect.w,
                            h: content_rect.h,
                            rgba: ws.theme.panel_bg,
                        });
                        if content_rect.w > 0 && content_rect.h > 0 {
                            frame_list.commands.push(DrawCmd::ClipPush {
                                x: content_rect.x,
                                y: content_rect.y,
                                w: content_rect.w,
                                h: content_rect.h,
                            });
                            frame_list.commands.extend(dl.commands);
                            frame_list.commands.push(DrawCmd::ClipPop);
                        }
                    }
                    Err(reason) => {
                        failed_panels += 1;
                        let ph = placeholder_draw_list(
                            content_rect,
                            ws.theme.error_bg,
                            ws.theme.text,
                            &format!("FAILED: {reason}"),
                        );
                        frame_list.commands.extend(ph.commands);
                    }
                }
            }
        } else {
            dormant_panels += 1;
            let ph = placeholder_draw_list(
                content_rect,
                ws.theme.dormant_bg,
                ws.theme.text_muted,
                &format!("DORMANT: {slot_kind}"),
            );
            frame_list.commands.extend(ph.commands);
        }

        frame_list.commands.push(DrawCmd::ClipPop);
        paint::paint(&frame_list, atlas, &ws.theme, fb);
    }

    let t1 = clock.now_us();
    Ok(FrameReport {
        frame_us: t1.saturating_sub(t0),
        panels_painted,
        dormant_panels,
        failed_panels,
    })
}
