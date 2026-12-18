//! Layout file v1 golden round-trip, negative validation, and dormant preservation (`d2`, `d3`, `d6`).

use editor_shell::dock::{DockNode, DockTree, PanelId, PanelSlot, SplitDir};
use editor_shell::layout_file::{self, Layout, LayoutError};
use std::path::PathBuf;

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("layout_v1.txt")
}

#[test]
fn layout_golden_round_trip_byte_identical() {
    let raw = std::fs::read_to_string(fixture_path())
        .expect("read layout_v1.txt")
        .replace("\r\n", "\n");
    let loaded = layout_file::load(&raw).expect("parse layout_v1.txt");
    let saved = layout_file::save(&loaded);
    assert_eq!(saved, raw);

    let expected = Layout {
        active_mode: "model".into(),
        perspectives: vec![
            (
                "model".into(),
                DockTree::from_root(DockNode::Split {
                    dir: SplitDir::Horizontal,
                    ratios: vec![17321, 48215],
                    children: vec![
                        DockNode::Panel(PanelSlot {
                            id: PanelId(1),
                            kind: "model.viewport".into(),
                            state: vec![0x01, 0x02, 0x03, 0x04],
                        }),
                        DockNode::Split {
                            dir: SplitDir::Vertical,
                            ratios: vec![43691, 21845],
                            children: vec![
                                DockNode::Tabs {
                                    active: 1,
                                    tabs: vec![
                                        PanelSlot {
                                            id: PanelId(2),
                                            kind: "model.inspector".into(),
                                            state: vec![0xaa, 0xbb, 0xcc, 0xdd],
                                        },
                                        PanelSlot {
                                            id: PanelId(3),
                                            kind: "model.outliner".into(),
                                            state: vec![],
                                        },
                                    ],
                                },
                                DockNode::Panel(PanelSlot {
                                    id: PanelId(4),
                                    kind: "dormant.unknown.panel".into(),
                                    state: vec![0xde, 0xad, 0xbe, 0xef],
                                }),
                            ],
                        },
                    ],
                })
                .unwrap(),
            ),
            (
                "render".into(),
                DockTree::from_root(DockNode::Split {
                    dir: SplitDir::Vertical,
                    ratios: vec![49152, 16384],
                    children: vec![
                        DockNode::Panel(PanelSlot {
                            id: PanelId(10),
                            kind: "render.viewport".into(),
                            state: vec![0x11, 0x22],
                        }),
                        DockNode::Tabs {
                            active: 0,
                            tabs: vec![
                                PanelSlot {
                                    id: PanelId(11),
                                    kind: "render.shadergraph".into(),
                                    state: vec![],
                                },
                                PanelSlot {
                                    id: PanelId(12),
                                    kind: "render.log".into(),
                                    state: vec![0xff, 0x00],
                                },
                            ],
                        },
                    ],
                })
                .unwrap(),
            ),
            (
                "engine".into(),
                DockTree::from_root(DockNode::Split {
                    dir: SplitDir::Horizontal,
                    ratios: vec![32768, 32768],
                    children: vec![
                        DockNode::Panel(PanelSlot {
                            id: PanelId(20),
                            kind: "engine.scene".into(),
                            state: vec![],
                        }),
                        DockNode::Panel(PanelSlot {
                            id: PanelId(21),
                            kind: "engine.timeline".into(),
                            state: vec![0x00, 0xff, 0x7f],
                        }),
                    ],
                })
                .unwrap(),
            ),
        ],
    };
    assert_eq!(loaded, expected);
}

#[test]
fn layout_rejects_bad_input() {
    let valid_raw = std::fs::read_to_string(fixture_path())
        .unwrap()
        .replace("\r\n", "\n");
    let mut current = layout_file::load(&valid_raw).unwrap();
    let baseline = current.clone();

    // Empty file
    assert!(matches!(layout_file::load_into(&mut current, ""), Err(LayoutError::EmptyInput)));
    assert_eq!(current, baseline);

    // Unknown schema= version
    assert!(matches!(
        layout_file::load_into(&mut current, "schema=99\nactive=m\nperspective m\n  panel 1 a -\n"),
        Err(LayoutError::UnsupportedSchema(_))
    ));
    assert_eq!(current, baseline);

    // Ratio of 0, 65536, negative, non-integer
    for bad_r in ["0 65536", "65536 0", "-10 65546", "abc 32768"] {
        let s = format!("schema=1\nactive=m\nperspective m\n  split h {bad_r}\n    panel 1 a -\n    panel 2 b -\n");
        assert!(
            matches!(layout_file::load(&s), Err(LayoutError::InvalidRatio(_))),
            "expected InvalidRatio for {bad_r}"
        );
    }

    // Duplicate panel id
    let dup = "schema=1\nactive=m\nperspective m\n  split h 32768 32768\n    panel 1 a -\n    panel 1 b -\n";
    assert!(matches!(layout_file::load(dup), Err(LayoutError::DuplicatePanelId(1))));

    // Split with fewer than two children
    let one_child = "schema=1\nactive=m\nperspective m\n  split h 32768 32768\n    panel 1 a -\n";
    assert!(matches!(layout_file::load(one_child), Err(LayoutError::InvalidSplitChildren { .. })));

    // CR inside input
    let with_cr = "schema=1\r\nactive=m\r\nperspective m\r\n  panel 1 a -\r\n";
    assert!(matches!(layout_file::load(with_cr), Err(LayoutError::InvalidCarriageReturn)));

    // Bad hex in state blob
    let bad_hex = "schema=1\nactive=m\nperspective m\n  panel 1 a xyz\n";
    assert!(matches!(layout_file::load(bad_hex), Err(LayoutError::InvalidHex(_))));

    // Windows path or .. in field
    for bad_ident in ["c:\\evil\\kind", "foo..bar", "C:drive"] {
        let s = format!("schema=1\nactive=m\nperspective m\n  panel 1 {bad_ident} -\n");
        assert!(matches!(layout_file::load(&s), Err(LayoutError::UnsafeIdentifier(_))));
    }

    // Nesting depth over MAX_LAYOUT_DEPTH (32)
    let mut deep = String::from("schema=1\nactive=m\nperspective m\n");
    for d in 1..=33 {
        deep.push_str(&"  ".repeat(d));
        deep.push_str("split h 32768 32768\n");
    }
    let err = layout_file::load(&deep).unwrap_err();
    assert!(matches!(err, LayoutError::MaxDepthExceeded { .. }));
    assert_eq!(current, baseline);
}

#[test]
fn layout_keeps_dormant_panels() {
    let raw = std::fs::read_to_string(fixture_path())
        .unwrap()
        .replace("\r\n", "\n");
    let layout = layout_file::load(&raw).unwrap();
    let dormant = layout
        .perspective("model")
        .unwrap()
        .find_panel(PanelId(4))
        .expect("dormant panel 4 present");
    assert_eq!(dormant.kind, "dormant.unknown.panel");
    assert_eq!(dormant.state, vec![0xde, 0xad, 0xbe, 0xef]);

    let resaved = layout_file::save(&layout);
    let orig_line = raw.lines().find(|l| l.contains("dormant.unknown.panel")).unwrap();
    let saved_line = resaved
        .lines()
        .find(|l| l.contains("dormant.unknown.panel"))
        .unwrap();
    assert_eq!(orig_line, saved_line);
}

#[test]
fn set_perspective_replaces_one_mode_and_keeps_dormant_panels_elsewhere() {
    let raw = std::fs::read_to_string(fixture_path())
        .expect("read layout_v1.txt")
        .replace("\r\n", "\n");
    let mut layout = layout_file::load(&raw).expect("parse layout_v1.txt");
    let model_before = layout.perspective("model").unwrap().clone();

    // Resize a split in the "render" perspective and store it back.
    let mut render = layout.perspective("render").unwrap().clone();
    render.resize(&[], vec![32768, 32768]).unwrap();
    layout.set_perspective("render", render.clone()).unwrap();
    // Append a brand-new perspective.
    let fresh = DockTree::new_single("studio.viewport_3d", vec![1, 2]).unwrap();
    layout.set_perspective("studio", fresh.clone()).unwrap();

    let reloaded = layout_file::load(&layout_file::save(&layout)).unwrap();
    assert_eq!(reloaded, layout);
    assert_eq!(reloaded.perspective("render"), Some(&render));
    assert_eq!(reloaded.perspective("studio"), Some(&fresh));
    // The dormant panel in the untouched perspective is preserved byte for byte.
    assert_eq!(reloaded.perspective("model"), Some(&model_before));
    assert!(layout_file::save(&reloaded).contains("dormant.unknown.panel deadbeef"));
    assert_eq!(reloaded.perspectives.len(), 4);

    // Unsafe mode names and invalid trees are refused without changing the layout.
    assert!(matches!(
        layout.set_perspective("../x", fresh.clone()),
        Err(LayoutError::UnsafeIdentifier(_))
    ));
    let mut broken = fresh;
    broken.root = DockNode::Split {
        dir: SplitDir::Vertical,
        ratios: vec![1, 2],
        children: vec![broken.root.clone(), broken.root.clone()],
    };
    assert!(matches!(
        layout.set_perspective("studio", broken),
        Err(LayoutError::Dock(_))
    ));
    assert_eq!(reloaded, layout);
}
