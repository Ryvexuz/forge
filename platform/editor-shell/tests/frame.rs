//! Software frame loop, 20-panel paint check, fake/real clock delay detection, and atlas fixture check (`d8`, `d9`).

#[path = "support/test_core.rs"]
mod test_core;

use editor_shell::atlas;
use editor_shell::dock::{DockTree, PanelId, Rect, SplitDir, RATIO_SCALE};
use editor_shell::frame::{run_frame, FakeClock, RealClock};
use editor_shell::layout_file::Layout;
use editor_shell::mode::Workspace;
use editor_shell::paint::Framebuffer;
use editor_shell::panel::{PanelProvider, RegisteredProvider};
use editor_shell::protocol::{DrawCmd, DrawList, PanelInputMsg, PanelOutputMsg};
use editor_shell::services::CoreAccess;
use editor_shell::theme::Theme;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use test_core::TestCore;

struct CountingPanel {
    kind: String,
    color: u32,
    calls: Arc<AtomicUsize>,
    busy_wait_us: u64,
}

impl PanelProvider for CountingPanel {
    fn kind(&self) -> &str {
        &self.kind
    }
    fn on_input(&mut self, _panel_id: PanelId, _msg: &PanelInputMsg) -> Vec<PanelOutputMsg> {
        vec![]
    }
    fn draw(
        &mut self,
        panel_id: PanelId,
        _core: &dyn CoreAccess,
        rect: Rect,
    ) -> Result<DrawList, String> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if self.busy_wait_us > 0 {
            let start = std::time::Instant::now();
            while (start.elapsed().as_micros() as u64) < self.busy_wait_us {
                std::hint::spin_loop();
            }
        }
        Ok(DrawList {
            commands: vec![
                DrawCmd::Rect {
                    x: rect.x + 2,
                    y: rect.y + 2,
                    w: (rect.w - 4).max(4),
                    h: (rect.h - 4).max(4),
                    rgba: self.color,
                },
                DrawCmd::Glyphs {
                    x: rect.x + 6,
                    y: rect.y + 6,
                    rgba: 0xffff_ffff,
                    cells: format!("P{}", panel_id.0).into_bytes(),
                },
            ],
        })
    }
    fn state(&self, _panel_id: PanelId) -> Vec<u8> {
        vec![]
    }
    fn restore_state(&mut self, _panel_id: PanelId, _bytes: &[u8]) {}
}

fn load_box_atlas() -> atlas::Atlas {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("atlas_box_8x16_v1.pgm");
    let bytes = std::fs::read(path).expect("read atlas_box_8x16_v1.pgm");
    atlas::load(&bytes).expect("load atlas")
}

#[test]
fn atlas_fixture_matches_generator() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("atlas_box_8x16_v1.pgm");
    let committed = std::fs::read(path).expect("read atlas fixture");
    let generated = atlas::generate_box_atlas_pgm();
    assert_eq!(committed, generated);
}

#[test]
fn frame_paints_every_panel() {
    let mut tree = DockTree::new_single("p.0", vec![]).unwrap();
    for i in 1..20usize {
        let rects = tree.rects(1280, 720).unwrap();
        let (target, rect) = rects
            .into_iter()
            .max_by_key(|(_, r)| (r.w as i64) * (r.h as i64))
            .unwrap();
        let dir = if rect.w >= rect.h {
            SplitDir::Horizontal
        } else {
            SplitDir::Vertical
        };
        tree.split(target, dir, RATIO_SCALE / 2, format!("p.{i}"), vec![])
            .unwrap();
    }

    let layout = Layout {
        active_mode: "m".into(),
        perspectives: vec![("m".into(), tree)],
    };
    let mut ws = Workspace::new(layout, Theme::default());
    let mut counters = Vec::new();
    for i in 0..20usize {
        let ctr = Arc::new(AtomicUsize::new(0));
        counters.push(Arc::clone(&ctr));
        ws.register_provider(RegisteredProvider::new(
            "test",
            Box::new(CountingPanel {
                kind: format!("p.{i}"),
                color: 0x3366_99ff + ((i as u32) * 0x0905_0300),
                calls: ctr,
                busy_wait_us: 0,
            }),
        ));
    }

    let mut core = TestCore::new();
    let atlas = load_box_atlas();
    let mut fb = Framebuffer::new(1280, 720);
    let clock = FakeClock::new(0);

    let rep = run_frame(&mut ws, &mut core, &atlas, &mut fb, &clock, &[]).unwrap();
    assert_eq!(rep.panels_painted, 20);
    for ctr in &counters {
        assert_eq!(ctr.load(Ordering::Relaxed), 1);
    }
    let full_hash = fb.hash_fnv1a64();

    // Removing any single panel changes the resulting framebuffer hash.
    for remove_idx in 0..20usize {
        let mut ws_sub = Workspace::new(ws.layout.clone(), Theme::default());
        for i in 0..20usize {
            if i == remove_idx {
                continue;
            }
            ws_sub.register_provider(RegisteredProvider::new(
                "test",
                Box::new(CountingPanel {
                    kind: format!("p.{i}"),
                    color: 0x3366_99ff + ((i as u32) * 0x0905_0300),
                    calls: Arc::new(AtomicUsize::new(0)),
                    busy_wait_us: 0,
                }),
            ));
        }
        let mut fb_sub = Framebuffer::new(1280, 720);
        let rep_sub = run_frame(&mut ws_sub, &mut core, &atlas, &mut fb_sub, &clock, &[]).unwrap();
        assert_eq!(rep_sub.panels_painted, 19);
        assert_eq!(rep_sub.dormant_panels, 1);
        assert_ne!(
            fb_sub.hash_fnv1a64(),
            full_hash,
            "removing panel {remove_idx} did not change framebuffer hash"
        );
    }
}

#[test]
fn frame_timer_detects_known_delay() {
    struct DelayingClockPanel {
        clock: Arc<FakeClock>,
        delay_us: u64,
    }
    impl PanelProvider for DelayingClockPanel {
        fn kind(&self) -> &str {
            "delay.panel"
        }
        fn on_input(&mut self, _panel_id: PanelId, _msg: &PanelInputMsg) -> Vec<PanelOutputMsg> {
            vec![]
        }
        fn draw(
            &mut self,
            _panel_id: PanelId,
            _core: &dyn CoreAccess,
            rect: Rect,
        ) -> Result<DrawList, String> {
            self.clock.advance(self.delay_us);
            Ok(DrawList {
                commands: vec![DrawCmd::Rect {
                    x: rect.x,
                    y: rect.y,
                    w: rect.w,
                    h: rect.h,
                    rgba: 0x1122_33ff,
                }],
            })
        }
        fn state(&self, _panel_id: PanelId) -> Vec<u8> {
            vec![]
        }
        fn restore_state(&mut self, _panel_id: PanelId, _bytes: &[u8]) {}
    }

    let atlas = load_box_atlas();
    let mut core = TestCore::new();

    // FakeClock exact delay detection
    let fake_clock = Arc::new(FakeClock::new(1_000));
    let layout = Layout {
        active_mode: "m".into(),
        perspectives: vec![("m".into(), DockTree::new_single("delay.panel", vec![]).unwrap())],
    };
    let mut ws = Workspace::new(layout, Theme::default());
    ws.register_provider(RegisteredProvider::new(
        "test",
        Box::new(DelayingClockPanel {
            clock: Arc::clone(&fake_clock),
            delay_us: 7_500,
        }),
    ));
    let mut fb = Framebuffer::new(320, 240);
    let rep = run_frame(&mut ws, &mut core, &atlas, &mut fb, fake_clock.as_ref(), &[]).unwrap();
    assert_eq!(rep.frame_us, 7_500);

    // RealClock 5000 us busy-wait lower bound
    let real_clock = RealClock::new();
    let layout_real = Layout {
        active_mode: "m".into(),
        perspectives: vec![("m".into(), DockTree::new_single("busy.panel", vec![]).unwrap())],
    };
    let mut ws_real = Workspace::new(layout_real, Theme::default());
    ws_real.register_provider(RegisteredProvider::new(
        "test",
        Box::new(CountingPanel {
            kind: "busy.panel".into(),
            color: 0x4455_66ff,
            calls: Arc::new(AtomicUsize::new(0)),
            busy_wait_us: 5_000,
        }),
    ));
    let rep_real = run_frame(&mut ws_real, &mut core, &atlas, &mut fb, &real_clock, &[]).unwrap();
    assert!(
        rep_real.frame_us >= 5_000,
        "expected >= 5000 us for 5000 us busy wait, got {} us",
        rep_real.frame_us
    );
}
