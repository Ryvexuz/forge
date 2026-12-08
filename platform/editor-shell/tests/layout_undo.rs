//! Layout command history: 10,000-edit full undo/redo exact round-trip (`d7`).

use editor_shell::dock::{DockTree, DropPlacement, PanelId, SplitDir, RATIO_SCALE};
use editor_shell::layout_cmd::{LayoutCmdError, LayoutCommand, LayoutHistory};
use editor_shell::layout_file::{self, Layout};

fn lcg(s: u64) -> u64 {
    s.wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407)
}

#[test]
fn layout_10000_edits_undo_to_start() {
    let mut tree = DockTree::new_single("model.viewport", vec![1, 2, 3, 4]).unwrap();
    let p2 = tree.split(PanelId(1), SplitDir::Horizontal, 32768, "model.inspector", vec![]).unwrap();
    let _p3 = tree.add_tab(p2, "model.outliner", vec![9]).unwrap();
    let mut layout = Layout {
        active_mode: "model".into(),
        perspectives: vec![
            ("model".into(), tree),
            (
                "render".into(),
                DockTree::new_single("render.viewport", vec![5, 6]).unwrap(),
            ),
        ],
    };

    let start_bytes = layout_file::save(&layout);
    let mut history = LayoutHistory::new(20_000);
    let mut rng = 0x1234_5678_9abc_def0u64;
    let mut applied = 0usize;

    while applied < 10_000 {
        rng = lcg(rng);
        let mode = layout.active_mode.clone();
        let ids = layout.perspective(&mode).unwrap().panel_ids();
        let paths = layout.perspective(&mode).unwrap().split_paths();
        let choice = rng % 6;

        let cmd = match choice {
            0 if ids.len() < 16 => {
                rng = lcg(rng);
                let target = ids[(rng as usize) % ids.len()];
                let dir = if rng.is_multiple_of(2) {
                    SplitDir::Horizontal
                } else {
                    SplitDir::Vertical
                };
                let ratio = 16384 + ((rng >> 8) as u32 % 32768);
                LayoutCommand::Split {
                    mode,
                    target,
                    dir,
                    ratio,
                    kind: "model.log".into(),
                    state: vec![(applied & 0xff) as u8],
                }
            }
            1 if ids.len() < 16 => {
                rng = lcg(rng);
                let target = ids[(rng as usize) % ids.len()];
                LayoutCommand::AddTab {
                    mode,
                    target,
                    kind: "model.timeline".into(),
                    state: vec![0xaa],
                }
            }
            2 if !paths.is_empty() => {
                rng = lcg(rng);
                let path = paths[(rng as usize) % paths.len()].clone();
                let cur_ratios = layout.perspective(&mode).unwrap().split_ratios(&path).unwrap();
                if cur_ratios.len() == 2 {
                    rng = lcg(rng);
                    let r0 = 10000 + ((rng >> 12) as u32 % 45536);
                    LayoutCommand::Resize {
                        mode,
                        split_path: path,
                        new_ratios: vec![r0, RATIO_SCALE - r0],
                    }
                } else {
                    continue;
                }
            }
            3 if ids.len() >= 2 => {
                rng = lcg(rng);
                let a = ids[(rng as usize) % ids.len()];
                rng = lcg(rng);
                let b = ids[(rng as usize) % ids.len()];
                if a == b {
                    continue;
                }
                LayoutCommand::Move {
                    mode,
                    panel: a,
                    target: b,
                    placement: DropPlacement::Tab,
                }
            }
            4 if ids.len() > 3 => {
                rng = lcg(rng);
                let target = ids[(rng as usize) % ids.len()];
                LayoutCommand::Close { mode, panel: target }
            }
            _ => {
                let next_mode = if mode == "model" { "render" } else { "model" };
                LayoutCommand::SwitchMode {
                    mode: next_mode.into(),
                }
            }
        };

        if history.apply(&mut layout, cmd).is_ok() {
            applied += 1;
        }
    }

    assert_eq!(history.undo_len(), 10_000);
    let end_bytes = layout_file::save(&layout);

    while history.undo(&mut layout).unwrap() {}
    assert_eq!(history.undo_len(), 0);
    assert_eq!(history.redo_len(), 10_000);
    assert_eq!(layout_file::save(&layout), start_bytes);

    while history.redo(&mut layout).unwrap() {}
    assert_eq!(history.undo_len(), 10_000);
    assert_eq!(layout_file::save(&layout), end_bytes);
}

#[test]
fn layout_history_enforces_depth_limit() {
    let mut layout = Layout {
        active_mode: "m".into(),
        perspectives: vec![("m".into(), DockTree::new_single("m.a", vec![]).unwrap())],
    };
    let mut history = LayoutHistory::new(2);
    for _ in 0..2 {
        history
            .apply(
                &mut layout,
                LayoutCommand::SwitchMode { mode: "m".into() },
            )
            .unwrap();
    }
    let err = history
        .apply(
            &mut layout,
            LayoutCommand::SwitchMode { mode: "m".into() },
        )
        .unwrap_err();
    assert_eq!(err, LayoutCmdError::HistoryDepthExceeded { max_depth: 2 });
}
