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

fn three_way() -> DockTree {
    let slot = |id: u64, kind: &str| {
        DockNode::Panel(PanelSlot {
            id: PanelId(id),
            kind: kind.into(),
            state: Vec::new(),
        })
    };
    DockTree::from_root(DockNode::Split {
        dir: SplitDir::Horizontal,
        ratios: vec![16384, 32768, 16384],
        children: vec![
            slot(1, "a.left"),
            DockNode::Tabs {
                active: 0,
                tabs: vec![
                    PanelSlot {
                        id: PanelId(2),
                        kind: "a.mid".into(),
                        state: Vec::new(),
                    },
                    PanelSlot {
                        id: PanelId(3),
                        kind: "a.left".into(),
                        state: vec![7],
                    },
                ],
            },
            slot(4, "a.right"),
        ],
    })
    .unwrap()
}

#[test]
fn panels_of_kind_lists_visible_and_dormant_tabs_in_tree_order() {
    let tree = three_way();
    assert_eq!(tree.panels_of_kind("a.left"), vec![PanelId(1), PanelId(3)]);
    assert_eq!(tree.panels_of_kind("a.right"), vec![PanelId(4)]);
    assert!(tree.panels_of_kind("missing").is_empty());
}

#[test]
fn drag_divider_moves_only_the_two_neighbours_and_clamps_to_min_extent() {
    let mut tree = three_way();
    // 1024 px wide: 64 ratio units per pixel. Drag the first divider 32 px right.
    let old = tree.drag_divider(&[], 0, 32, 1024, 8).unwrap();
    assert_eq!(old, vec![16384, 32768, 16384]);
    assert_eq!(
        tree.split_ratios(&[]).unwrap(),
        vec![16384 + 2048, 32768 - 2048, 16384]
    );
    let rects = tree.rects(1024, 600).unwrap();
    assert_eq!(rects[0].1.w, 256 + 32);
    assert_eq!(rects[2].1.x, 768);
    assert_tiling(&rects, 1024, 600);

    // A huge drag stops when the right neighbour reaches the 8 px minimum.
    tree.drag_divider(&[], 1, 5000, 1024, 8).unwrap();
    let rects = tree.rects(1024, 600).unwrap();
    assert_eq!(rects[2].1.w, 8);
    assert_tiling(&rects, 1024, 600);
    assert_eq!(
        tree.split_ratios(&[]).unwrap().iter().sum::<u32>(),
        RATIO_SCALE
    );

    // A huge negative drag stops at the left neighbour's minimum.
    tree.drag_divider(&[], 0, -5000, 1024, 8).unwrap();
    let rects = tree.rects(1024, 600).unwrap();
    assert_eq!(rects[0].1.w, 8);
    assert_tiling(&rects, 1024, 600);

    // Errors leave the ratios unchanged.
    let before = tree.split_ratios(&[]).unwrap();
    assert_eq!(
        tree.drag_divider(&[], 2, 4, 1024, 8),
        Err(DockError::InvalidSplitPath)
    );
    assert_eq!(
        tree.drag_divider(&[0], 0, 4, 1024, 8),
        Err(DockError::InvalidSplitPath)
    );
    assert!(matches!(
        tree.drag_divider(&[], 0, 4, 4, 8),
        Err(DockError::WindowTooSmall { .. })
    ));
    assert_eq!(tree.split_ratios(&[]).unwrap(), before);
}

#[test]
fn split_rect_matches_the_rects_of_its_children() {
    let tree = DockTree::from_root(DockNode::Split {
        dir: SplitDir::Vertical,
        ratios: vec![4734, 56434, 4368],
        children: vec![
            DockNode::Panel(PanelSlot {
                id: PanelId(1),
                kind: "top".into(),
                state: Vec::new(),
            }),
            DockNode::Split {
                dir: SplitDir::Horizontal,
                ratios: vec![17204, 48332],
                children: vec![
                    DockNode::Panel(PanelSlot {
                        id: PanelId(2),
                        kind: "left".into(),
                        state: Vec::new(),
                    }),
                    DockNode::Panel(PanelSlot {
                        id: PanelId(3),
                        kind: "right".into(),
                        state: Vec::new(),
                    }),
                ],
            },
            DockNode::Panel(PanelSlot {
                id: PanelId(4),
                kind: "bottom".into(),
                state: Vec::new(),
            }),
        ],
    })
    .unwrap();
    for (w, h) in [(1280, 720), (1024, 640), (1919, 1081)] {
        let rects = tree.rects(w, h).unwrap();
        assert_eq!(
            tree.split_rect(&[], w, h).unwrap(),
            (SplitDir::Vertical, Rect { x: 0, y: 0, w, h })
        );
        let (dir, body) = tree.split_rect(&[1], w, h).unwrap();
        assert_eq!(dir, SplitDir::Horizontal);
        let (left, right) = (rects[1].1, rects[2].1);
        assert_eq!(
            body,
            Rect {
                x: 0,
                y: left.y,
                w: left.w + right.w,
                h: left.h
            }
        );
    }
    assert_eq!(
        tree.split_rect(&[0], 10, 10),
        Err(DockError::InvalidSplitPath)
    );
    assert_eq!(
        tree.split_rect(&[7], 10, 10),
        Err(DockError::InvalidSplitPath)
    );
}
