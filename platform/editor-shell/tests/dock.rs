//! Dock tree invariant & exact integer rectangle tests (`d1`).

use editor_shell::dock::{DockError, DockNode, DockTree, DropPlacement, PanelId, PanelSlot, Rect, SplitDir, RATIO_SCALE};

fn assert_tiling(rects: &[(PanelId, Rect)], w: i32, h: i32) {
    let mut covered = vec![0u32; (w as usize) * (h as usize)];
    for (pid, r) in rects {
        assert!(r.w > 0 && r.h > 0, "panel {} has non-positive rect {:?}", pid.0, r);
        assert!(r.x >= 0 && r.y >= 0 && r.x + r.w <= w && r.y + r.h <= h);
        for y in r.y..(r.y + r.h) {
            for x in r.x..(r.x + r.w) {
                let idx = (y as usize) * (w as usize) + (x as usize);
                covered[idx] += 1;
            }
        }
    }
    for (idx, &count) in covered.iter().enumerate() {
        assert_eq!(count, 1, "pixel {idx} covered {count} times in {w}x{h}");
    }
}

#[test]
fn dock_rects_exact_integer_math() {
    // 1001x777 odd size: 3-way horizontal split with 1/65536 ratios; remainder pixel goes to last child.
    let tree = DockTree::from_root(DockNode::Split {
        dir: SplitDir::Horizontal,
        ratios: vec![21845, 21845, 21846],
        children: vec![
            DockNode::Panel(PanelSlot {
                id: PanelId(1),
                kind: "a".into(),
                state: vec![],
            }),
            DockNode::Panel(PanelSlot {
                id: PanelId(2),
                kind: "b".into(),
                state: vec![],
            }),
            DockNode::Panel(PanelSlot {
                id: PanelId(3),
                kind: "c".into(),
                state: vec![],
            }),
        ],
    })
    .unwrap();

    // Hand-worked values for width 1001:
    // child 0: (1001 * 21845) / 65536 = 333
    // child 1: (1001 * 21845) / 65536 = 333
    // child 2 (last): 1001 - 333 - 333 = 335
    let r1001 = tree.rects(1001, 777).unwrap();
    assert_eq!(
        r1001,
        vec![
            (PanelId(1), Rect { x: 0, y: 0, w: 333, h: 777 }),
            (PanelId(2), Rect { x: 333, y: 0, w: 333, h: 777 }),
            (PanelId(3), Rect { x: 666, y: 0, w: 335, h: 777 }),
        ]
    );
    assert_tiling(&r1001, 1001, 777);

    for (w, h) in [(1280, 720), (1920, 1080), (3840, 2160)] {
        let rects = tree.rects(w, h).unwrap();
        assert_tiling(&rects, w, h);
    }

    // Too-small window returns a named error, never negative dimensions.
    let err = tree.rects(10, 10).unwrap_err();
    assert!(matches!(err, DockError::WindowTooSmall { .. }));
}

#[test]
fn dock_edits_keep_tree_valid() {
    let mut tree = DockTree::new_single("model.viewport", vec![1, 2]).unwrap();
    let p1 = PanelId(1);
    let p2 = tree.split(p1, SplitDir::Horizontal, 32768, "model.inspector", vec![]).unwrap();
    let p3 = tree.add_tab(p2, "model.outliner", vec![3]).unwrap();
    let p4 = tree.split(p1, SplitDir::Vertical, 49152, "model.log", vec![]).unwrap();
    tree.validate().unwrap();

    // Close p3 and verify PanelId(3) is never reused by subsequent edits.
    let closed = tree.close(p3).unwrap();
    assert_eq!(closed.id, p3);
    let p5 = tree.split(p2, SplitDir::Vertical, 16384, "model.timeline", vec![]).unwrap();
    assert!(p5.0 > p3.0);

    // Move p4 onto p5 as a tab, then resize root split.
    tree.move_panel(p4, p5, DropPlacement::Tab).unwrap();
    tree.validate().unwrap();
    let paths = tree.split_paths();
    tree.resize(&paths[0], vec![20000, RATIO_SCALE - 20000]).unwrap();
    tree.validate().unwrap();

    // Invalid edits return named errors.
    assert!(matches!(
        tree.split(p1, SplitDir::Horizontal, 0, "x", vec![]),
        Err(DockError::InvalidRatio(0))
    ));
    assert!(matches!(
        tree.split(p1, SplitDir::Horizontal, RATIO_SCALE, "x", vec![]),
        Err(DockError::InvalidRatio(RATIO_SCALE))
    ));
    assert!(matches!(
        tree.move_panel(p1, p1, DropPlacement::Tab),
        Err(DockError::InvalidMoveSamePanel(_))
    ));
    assert!(matches!(
        tree.close(PanelId(999)),
        Err(DockError::PanelNotFound(_))
    ));
}
