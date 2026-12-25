//! Responsive Studio shell (GAP2-06 track b): dock reflow, layout-relative hitboxes, persisted
//! dock splits, the reflect inspector and Linux shortcut parity.
use crate::run_tmp;

use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::{
        self, ModeUiAction, ModeUiFrame, REFERENCE_INSPECTOR, UiRect, hit_test_mode_ui,
        hit_test_mode_ui_in, mode_ui_hitboxes,
    },
    reflect_inspector::{EditOutcome, InspectorError, ReflectInspector},
    shell_context::{REFERENCE_LEGEND, VIEWS, view_at, view_for_function_key, view_hitboxes},
    studio_shell::{Keymap, StudioId, StudioMode},
    ui_compositor::{
        BODY_SPLIT_PATH, KIND_VIEWPORT, STUDIO_PERSPECTIVE, StudioDockLayout, StudioUiCompositor,
    },
    win32_host::HostEvent as Event,
};
use editor_shell::dock::{DockNode, PanelId, PanelSlot, Rect};
use editor_shell::layout_file;
use reflect::path::AccessError;
use reflect::value::Value;
use std::mem::discriminant;

const SIZES: [(i32, i32); 3] = [(1024, 640), (1280, 720), (1920, 1080)];
const STUDIOS: [StudioId; 9] = [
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

fn ui(r: Rect) -> UiRect {
    UiRect::new(r.x, r.y, r.w, r.h)
}

fn disjoint(a: UiRect, b: UiRect) -> bool {
    a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y
}

fn inside(inner: UiRect, outer: UiRect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.w <= outer.x + outer.w
        && inner.y + inner.h <= outer.y + outer.h
}

fn center(r: UiRect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

fn corners(r: UiRect) -> [(i32, i32); 4] {
    let (x1, y1) = (r.x + r.w - 1, r.y + r.h - 1);
    [(r.x, r.y), (x1, r.y), (r.x, y1), (x1, y1)]
}

/// Layouts to check: the three target sizes, plus dragged inspector splits at both extremes.
fn layouts() -> Vec<(String, StudioDockLayout)> {
    let mut out: Vec<_> = SIZES
        .iter()
        .map(|&(w, h)| (format!("{w}x{h}"), StudioDockLayout::compute(w, h)))
        .collect();
    let mut narrow = StudioDockLayout::compute(1024, 640);
    narrow
        .drag_split(&BODY_SPLIT_PATH, 0, -60, 1024, 640)
        .unwrap();
    out.push(("1024x640 inspector -60".into(), narrow));
    let mut wide = StudioDockLayout::compute(1920, 1080);
    wide.drag_split(&BODY_SPLIT_PATH, 0, 120, 1920, 1080)
        .unwrap();
    out.push(("1920x1080 inspector +120".into(), wide));
    out
}

#[test]
fn dock_panels_tile_the_window_without_overlap_at_every_size() {
    for (name, layout) in layouts() {
        let (w, h) = (
            layout.top_bar.w,
            layout.top_bar.h + layout.inspector.h + layout.bottom_legend.h,
        );
        assert!(layout.has_zero_overlap(), "{name}: panels overlap");
        let area: i64 = layout
            .panel_rects
            .iter()
            .map(|(_, r)| i64::from(r.w) * i64::from(r.h))
            .sum();
        assert_eq!(
            area,
            i64::from(w) * i64::from(h),
            "{name}: panels leave gaps"
        );
        for (id, r) in &layout.panel_rects {
            assert!(r.w > 0 && r.h > 0, "{name}: panel {id} is empty");
            assert!(r.x >= 0 && r.y >= 0 && r.x + r.w <= w && r.y + r.h <= h);
        }
        assert!(
            disjoint(ui(layout.inspector), ui(layout.viewport)),
            "{name}"
        );
        assert_eq!(
            layout.inspector.x + layout.inspector.w,
            layout.viewport.x,
            "{name}"
        );
        assert_eq!(layout.bottom_legend.y + layout.bottom_legend.h, h, "{name}");
    }
}

#[test]
fn reference_layout_hitboxes_are_byte_identical_to_the_fixed_constants() {
    let layout = StudioDockLayout::compute(1280, 720);
    assert_eq!(ui(layout.inspector), REFERENCE_INSPECTOR);
    assert_eq!(ui(layout.bottom_legend), REFERENCE_LEGEND);
    let frame = ModeUiFrame::from_layout(&layout);
    assert_eq!(frame, ModeUiFrame::REFERENCE);
    assert_eq!(view_hitboxes(&layout), VIEWS);
    for studio in STUDIOS {
        for r in mode_ui_hitboxes(studio) {
            assert_eq!(frame.rect(r), r, "{studio:?}");
        }
        // Every pixel of the inspector column and a margin of viewport, clicks and drags.
        for y in 0..720 {
            for x in 0..400 {
                for drag in [false, true] {
                    assert_eq!(
                        hit_test_mode_ui_in(frame, studio, x, y, drag),
                        hit_test_mode_ui(studio, x, y, drag),
                        "{studio:?} at ({x}, {y}) drag={drag}"
                    );
                }
            }
        }
    }
    // The existing literal footer coordinates still select views.
    for (i, (mode, ..)) in VIEWS.iter().enumerate() {
        assert_eq!(view_at(&layout, 896 + 78 * i as i32, 691), Some(*mode));
    }
    assert_eq!(
        view_at(&layout, 935, 691),
        None,
        "gap between footer buttons"
    );
}

#[test]
fn mode_panel_hitboxes_reflow_inside_the_inspector_without_overlap() {
    for (name, layout) in layouts() {
        let frame = ModeUiFrame::from_layout(&layout);
        for studio in STUDIOS {
            let reference = mode_ui_hitboxes(studio);
            assert!(!reference.is_empty(), "{studio:?}");
            let placed: Vec<UiRect> = reference.iter().map(|&r| frame.rect(r)).collect();
            for (i, (&r, &p)) in reference.iter().zip(&placed).enumerate() {
                assert!(p.w > 0 && p.h > 0, "{name} {studio:?} #{i} empty: {p:?}");
                assert!(
                    inside(r, REFERENCE_INSPECTOR),
                    "{studio:?} #{i} reference {r:?}"
                );
                assert!(inside(p, frame.inspector), "{name} {studio:?} #{i} {p:?}");
                assert!(disjoint(p, ui(layout.viewport)), "{name} {studio:?} #{i}");
                for (j, (&r2, &p2)) in reference.iter().zip(&placed).enumerate().skip(i + 1) {
                    assert!(
                        disjoint(r, r2),
                        "{studio:?} reference #{i} {r:?} overlaps #{j} {r2:?}"
                    );
                    assert!(
                        disjoint(p, p2),
                        "{name} {studio:?} #{i} {p:?} overlaps #{j} {p2:?}"
                    );
                }
                // The placed rect resolves the same action as the reference rect.
                let (rx, ry) = center(r);
                let want = hit_test_mode_ui(studio, rx, ry, false)
                    .unwrap_or_else(|| panic!("{studio:?} #{i} {r:?} has no action"));
                let (px, py) = center(p);
                let got = hit_test_mode_ui_in(frame, studio, px, py, false);
                assert_eq!(
                    got.map(|a| discriminant(&a)),
                    Some(discriminant(&want)),
                    "{name} {studio:?} #{i}"
                );
                if !matches!(
                    want,
                    ModeUiAction::ImagePaintStart { .. }
                        | ModeUiAction::MediaScrub(_)
                        | ModeUiAction::EdaToggleCell { .. }
                ) {
                    assert_eq!(got, Some(want), "{name} {studio:?} #{i}");
                }
                for (cx, cy) in corners(p) {
                    let got = hit_test_mode_ui_in(frame, studio, cx, cy, false);
                    assert_eq!(
                        got.map(|a| discriminant(&a)),
                        Some(discriminant(&want)),
                        "{name} {studio:?} #{i} corner ({cx}, {cy})"
                    );
                }
            }
        }
        // Continuous controls keep their full range at every size.
        let canvas = frame.rect(modes_ui::IMG_CANVAS_RECT);
        let [tl, _, _, br] = corners(canvas);
        for drag in [false, true] {
            let start = hit_test_mode_ui_in(frame, StudioId::ImageTexture, tl.0, tl.1, drag);
            let end = hit_test_mode_ui_in(frame, StudioId::ImageTexture, br.0, br.1, drag);
            let (s, e) = if drag {
                (
                    ModeUiAction::ImagePaintDrag { u: 0.0, v: 0.0 },
                    ModeUiAction::ImagePaintDrag { u: 1.0, v: 1.0 },
                )
            } else {
                (
                    ModeUiAction::ImagePaintStart { u: 0.0, v: 0.0 },
                    ModeUiAction::ImagePaintStart { u: 1.0, v: 1.0 },
                )
            };
            assert_eq!(
                (start, end),
                (Some(s), Some(e)),
                "{name} canvas drag={drag}"
            );
        }
        let grid = frame.rect(modes_ui::EDA_GRID_RECT);
        let [tl, _, _, br] = corners(grid);
        assert_eq!(
            hit_test_mode_ui_in(frame, StudioId::Eda, tl.0, tl.1, false),
            Some(ModeUiAction::EdaToggleCell { gx: 0, gy: 0 }),
            "{name}"
        );
        assert_eq!(
            hit_test_mode_ui_in(frame, StudioId::Eda, br.0, br.1, false),
            Some(ModeUiAction::EdaToggleCell { gx: 15, gy: 9 }),
            "{name}"
        );
        let timeline = frame.rect(modes_ui::MEDIA_TIMELINE_RECT);
        let Some(ModeUiAction::MediaScrub(first)) =
            hit_test_mode_ui_in(frame, StudioId::Media, timeline.x, timeline.y, true)
        else {
            panic!("{name}: timeline start is not a scrub");
        };
        let Some(ModeUiAction::MediaScrub(last)) = hit_test_mode_ui_in(
            frame,
            StudioId::Media,
            timeline.x + timeline.w - 1,
            timeline.y,
            true,
        ) else {
            panic!("{name}: timeline end is not a scrub");
        };
        assert!(first < 0.01 && last > 0.99, "{name}: scrub {first}..{last}");
    }
}

#[test]
fn view_buttons_follow_the_bottom_legend() {
    for (name, layout) in layouts() {
        let views = view_hitboxes(&layout);
        let legend = ui(layout.bottom_legend);
        for (i, &(mode, label, action, rect)) in views.iter().enumerate() {
            assert_eq!((mode, label, action), (VIEWS[i].0, VIEWS[i].1, VIEWS[i].2));
            assert!(
                rect.w > 0 && rect.h > 0 && inside(rect, legend),
                "{name} {label} {rect:?}"
            );
            assert!(disjoint(rect, ui(layout.viewport)) && disjoint(rect, ui(layout.inspector)));
            let (x, y) = center(rect);
            assert_eq!(view_at(&layout, x, y), Some(mode), "{name} {label}");
            if i > 0 {
                assert!(disjoint(views[i - 1].3, rect), "{name}");
                assert_eq!(rect.x - views[i - 1].3.x, 78, "{name}: reference pitch");
            }
        }
        // Right-aligned with the reference margin.
        assert_eq!(
            legend.x + legend.w - (views[3].3.x + views[3].3.w),
            1280 - 1166,
            "{name}"
        );
    }
}

/// The default Studio tree with a dormant tab behind the viewport.
fn tree_with_dormant_tab() -> editor_shell::dock::DockTree {
    let mut tree = StudioDockLayout::default_tree();
    let DockNode::Split { children, .. } = &mut tree.root else {
        panic!("root split");
    };
    let DockNode::Split { children: body, .. } = &mut children[1] else {
        panic!("body split");
    };
    let DockNode::Panel(viewport) = body[1].clone() else {
        panic!("viewport panel");
    };
    assert_eq!(viewport.kind, KIND_VIEWPORT);
    body[1] = DockNode::Tabs {
        active: 0,
        tabs: vec![
            viewport,
            PanelSlot {
                id: PanelId(8),
                kind: "studio.reflect_inspector".into(),
                state: vec![0xca, 0xfe, 0x00, 0x01],
            },
        ],
    };
    tree.next_panel_id = 9;
    tree.validate().unwrap();
    tree
}

#[test]
fn dock_splits_persist_through_layout_file_and_keep_dormant_panels() {
    let mut layout = StudioDockLayout::from_tree(tree_with_dormant_tab(), 1280, 720).unwrap();
    assert_eq!(layout.inspector.w, 336);
    layout
        .drag_split(&BODY_SPLIT_PATH, 0, 48, 1280, 720)
        .unwrap();
    assert_eq!(layout.inspector.w, 384);
    assert_eq!(layout.viewport.x, 384);
    assert!(layout.has_zero_overlap());

    // An existing file with another perspective (and its own dormant panel) is kept.
    let other = "schema=1\nactive=model\nperspective model\n  split h 32768 32768\n    panel 1 model.viewport -\n    tabs 0\n      panel 2 model.outliner -\n      panel 3 dormant.unknown.panel deadbeef\n";
    let base = layout_file::load(other).unwrap();
    let text = layout.save_layout_text(Some(&base)).unwrap();
    assert!(
        text.starts_with(other),
        "other perspective rewritten:\n{text}"
    );
    assert!(text.contains(&format!("perspective {STUDIO_PERSPECTIVE}\n")));
    assert!(text.contains("panel 8 studio.reflect_inspector cafe0001\n"));

    // Restoring at another size keeps the ratios, so the split scales with the window.
    let (restored, file) = StudioDockLayout::load_layout_text(&text, 1920, 1080).unwrap();
    assert_eq!(restored.tree, layout.tree);
    assert_eq!(file.perspective("model"), base.perspective("model"));
    assert_eq!(file.active_mode, "model");
    let ratio = restored.tree.split_ratios(&BODY_SPLIT_PATH).unwrap()[0];
    assert_eq!(
        restored.inspector.w,
        (1920 * i64::from(ratio) / 65536) as i32
    );
    assert_eq!(restored.inspector.w, 576);
    assert!(restored.has_zero_overlap());
    assert_eq!(
        layout_file::save(&file),
        text,
        "load/save is byte-identical"
    );

    // Bad files are refused.
    assert!(
        StudioDockLayout::load_layout_text(other, 1280, 720).is_err(),
        "no studio perspective"
    );
    let mut hidden = tree_with_dormant_tab();
    hidden.set_active_tab(PanelId(8)).unwrap();
    assert!(
        StudioDockLayout::from_tree(hidden, 1280, 720)
            .unwrap_err()
            .contains("not visible")
    );
    assert!(StudioDockLayout::load_layout_text("schema=1\nactive=studio\n", 1280, 720).is_err());

    // A drag that cannot fit leaves the layout as it was.
    let before = layout.tree.clone();
    assert!(layout.drag_split(&[9], 0, 10, 1280, 720).is_err());
    assert_eq!(layout.tree, before);
}

#[test]
fn compositor_saves_restores_and_resizes_dock_splits_on_disk() {
    let dir = run_tmp::run_tmp().join("shell-responsive-layout");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("studio.layout");

    let mut ui = StudioUiCompositor::new(1280, 720);
    ui.layout = StudioDockLayout::from_tree(tree_with_dormant_tab(), 1280, 720).unwrap();
    ui.layout
        .drag_split(&BODY_SPLIT_PATH, 0, -40, 1280, 720)
        .unwrap();
    ui.save_layout(&path).unwrap();
    assert!(!path.with_extension("layout.tmp").exists());

    let mut fresh = StudioUiCompositor::new(1024, 640);
    assert_eq!(fresh.layout.tree, StudioDockLayout::default_tree());
    fresh.load_layout(&path, 1024, 640).unwrap();
    assert_eq!(fresh.layout.tree, ui.layout.tree);
    assert_eq!(fresh.layout.inspector.w, 1024 * 15156 / 65536);
    fresh.resize(1920, 1080);
    assert_eq!(
        fresh.layout.tree, ui.layout.tree,
        "resize keeps the dragged split"
    );
    assert!(fresh.layout.has_zero_overlap());

    // A failed load leaves the compositor untouched.
    std::fs::write(dir.join("broken.layout"), "schema=2\n").unwrap();
    let kept = fresh.layout.tree.clone();
    assert!(
        fresh
            .load_layout(&dir.join("broken.layout"), 1920, 1080)
            .is_err()
    );
    assert!(
        fresh
            .load_layout(&dir.join("missing.layout"), 1920, 1080)
            .is_err()
    );
    assert_eq!(fresh.layout.tree, kept);

    // Saving again keeps the dormant tab byte for byte.
    fresh.save_layout(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("panel 8 studio.reflect_inspector cafe0001\n"));
    std::fs::remove_dir_all(&dir).unwrap();
}

reflect::reflect! {
    pub enum DockSide { Left, Right, Bottom }
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct Margins {
        #[reflect(label = "Left", unit = "px", min = 0.0, max = 64.0)]
        pub left: i64,
        #[reflect(label = "Top", unit = "px", min = 0.0, max = 64.0)]
        pub top: u64,
    }
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct PanelProps {
        #[reflect(label = "Title")]
        pub title: String,
        #[reflect(label = "Width", unit = "px", min = 120.0, max = 640.0)]
        pub width_px: i64,
        #[reflect(label = "Opacity", min = 0.0, max = 1.0)]
        pub opacity: f64,
        #[reflect(label = "Visible")]
        pub visible: bool,
        #[reflect(label = "Dock")]
        pub dock: DockSide,
        #[reflect(label = "Margins")]
        pub margins: Margins,
        #[reflect(label = "Stops")]
        pub stops: Vec<f64>,
        #[reflect(label = "Id", readonly)]
        pub id: u64,
    }
}

fn props() -> PanelProps {
    PanelProps {
        title: "Inspector".into(),
        width_px: 336,
        opacity: 0.9,
        visible: true,
        dock: DockSide::Left,
        margins: Margins { left: 8, top: 4 },
        stops: vec![0.25, 0.75],
        id: 7,
    }
}

#[test]
fn reflect_inspector_edits_typed_fields_with_clamping_and_undo() {
    let original = props();
    let mut insp = ReflectInspector::new(original.clone());

    let rows = insp.rows();
    let paths: Vec<&str> = rows.iter().map(|r| r.widget.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "title",
            "width_px",
            "opacity",
            "visible",
            "dock",
            "margins",
            "margins.left",
            "margins.top",
            "stops",
            "stops[0]",
            "id"
        ]
    );
    let width = &rows[1];
    assert_eq!(
        (width.widget.min, width.widget.max),
        (Some(120.0), Some(640.0))
    );
    assert_eq!(width.value, Some(Value::I64(336)));
    assert_eq!(rows[9].value, Some(Value::F64(0.25)));
    assert!(rows[10].widget.readonly);
    assert!(
        insp.to_text().contains(
            "widget path=width_px kind=i64 label=\"Width\" unit=\"px\" min=120 max=640\n"
        )
    );

    // Typed edits, clamped into range.
    assert_eq!(
        insp.set_f64("opacity", 1.7).unwrap(),
        EditOutcome::Applied {
            path: "opacity".into(),
            old: Value::F64(0.9),
            new: Value::F64(1.0),
            clamped: true
        }
    );
    assert!(matches!(
        insp.set_i64("width_px", 5000).unwrap(),
        EditOutcome::Applied { clamped: true, .. }
    ));
    assert_eq!(insp.target().width_px, 640);
    assert!(matches!(
        insp.nudge("width_px", -10_000.0).unwrap(),
        EditOutcome::Applied { clamped: true, .. }
    ));
    assert_eq!(insp.target().width_px, 120);
    insp.nudge("width_px", 30.4).unwrap();
    assert_eq!(insp.target().width_px, 150);
    insp.set_i64("margins.left", -5).unwrap();
    assert_eq!(insp.target().margins.left, 0);
    insp.set_u64("margins.top", 99).unwrap();
    assert_eq!(insp.target().margins.top, 64);
    insp.set_enum("dock", "Bottom").unwrap();
    insp.set_bool("visible", false).unwrap();
    insp.set_text("title", "Props").unwrap();
    // List elements have no range of their own.
    assert!(matches!(
        insp.set_f64("stops[1]", 3.5).unwrap(),
        EditOutcome::Applied { clamped: false, .. }
    ));
    assert_eq!(insp.undo_depth(), 10);

    // Refused edits leave the value and the history unchanged.
    let snapshot = insp.target().clone();
    assert!(matches!(
        insp.set_text("width_px", "wide"),
        Err(InspectorError::Access(AccessError::WrongKind { .. }))
    ));
    assert!(matches!(
        insp.set_u64("id", 9),
        Err(InspectorError::Access(AccessError::ReadOnly { .. }))
    ));
    assert!(matches!(
        insp.set_f64("opacity", f64::NAN),
        Err(InspectorError::Access(AccessError::NonFinite { .. }))
    ));
    assert!(matches!(
        insp.set_enum("dock", "Top"),
        Err(InspectorError::Access(AccessError::WrongKind { .. }))
    ));
    assert!(matches!(
        insp.set_f64("missing", 1.0),
        Err(InspectorError::Access(AccessError::NoField { .. }))
    ));
    assert!(matches!(
        insp.set_f64("stops[9]", 1.0),
        Err(InspectorError::Access(AccessError::IndexOutOfRange { .. }))
    ));
    assert!(matches!(
        insp.set_f64("bad..path", 1.0),
        Err(InspectorError::Path(_))
    ));
    assert!(matches!(
        insp.nudge("title", 1.0),
        Err(InspectorError::NotNumeric { .. })
    ));
    assert_eq!(
        insp.set_f64("opacity", 2.0).unwrap(),
        EditOutcome::Unchanged { clamped: true }
    );
    assert_eq!(insp.target(), &snapshot);
    assert_eq!(insp.undo_depth(), 10);

    // Undo every step back to the original, then redo them all.
    let edited = insp.target().clone();
    while insp.undo().unwrap() {}
    assert_eq!(insp.target(), &original);
    assert_eq!((insp.undo_depth(), insp.redo_depth()), (0, 10));
    assert!(!insp.undo().unwrap());
    while insp.redo().unwrap() {}
    assert_eq!(insp.target(), &edited);

    // A new edit after an undo discards the redo branch.
    insp.undo().unwrap();
    insp.undo().unwrap();
    insp.set_f64("opacity", 0.5).unwrap();
    assert_eq!(insp.redo_depth(), 0);
    assert!(!insp.redo().unwrap());
    insp.undo().unwrap();
    assert_eq!(insp.target().opacity, 1.0);
    assert_eq!(
        insp.into_target().title,
        "Inspector",
        "the title edit was undone"
    );
}

fn app() -> App {
    let mut app = App::new();
    app.paused = true;
    app
}

fn click(a: &mut App, (x, y): (i32, i32)) {
    for event in [
        Event::Click { x, y },
        Event::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
        Event::ViewportPointerUp,
    ] {
        assert!(a.handle_event(event).unwrap());
    }
}

fn state(a: &App) -> (StudioMode, StudioId, Vec<StudioMode>) {
    (
        a.workspace.active_mode,
        a.active_studio,
        a.workspace.mounted_modes(),
    )
}

#[test]
fn linux_shortcut_parity_f1_to_f4_and_ctrl_z_y_s() {
    // The default keymap resolves F1–F4 through the same actions as the footer buttons.
    let keymap = Keymap::default();
    for n in 1..=4u8 {
        assert_eq!(
            view_for_function_key(&keymap, n),
            Some(VIEWS[usize::from(n) - 1].0)
        );
    }
    assert_eq!(view_for_function_key(&keymap, 5), None);
    assert_eq!(
        keymap.bindings.get("Ctrl+Z").map(String::as_str),
        Some("undo")
    );
    assert_eq!(
        keymap.bindings.get("Ctrl+S").map(String::as_str),
        Some("save_workspace")
    );

    // F-keys and footer clicks land in the same state.
    let mut a = app();
    let views = view_hitboxes(a.framebuffer().layout());
    let frame = ModeUiFrame::from_layout(a.framebuffer().layout());
    for n in 1..=4u8 {
        let i = usize::from(n) - 1;
        a.handle_event(Event::FunctionKey(n)).unwrap();
        let by_key = state(&a);
        assert_eq!(by_key.0, VIEWS[i].0, "F{n}");
        assert_eq!(by_key.2, [VIEWS[i].0], "F{n} mounts only its view");
        a.handle_event(Event::FunctionKey(n % 4 + 1)).unwrap();
        assert_ne!(state(&a).0, by_key.0);
        click(&mut a, center(views[i].3));
        assert_eq!(
            state(&a),
            by_key,
            "footer button {} differs from F{n}",
            VIEWS[i].1
        );
    }

    // Ctrl+Z / Ctrl+Y walk the Media edit history (split made through the reflowed hitbox).
    a.handle_event(Event::FunctionKey(4)).unwrap();
    assert_eq!(a.active_studio, StudioId::Media);
    let timeline = frame.rect(modes_ui::MEDIA_TIMELINE_RECT);
    click(&mut a, (timeline.x + timeline.w / 5, center(timeline).1));
    let original = a.timeline_view.timeline.clone();
    let clips = a.workspace.interactive.media.clips.len();
    click(&mut a, center(frame.rect(modes_ui::MEDIA_SPLIT_BTN)));
    let split = a.timeline_view.timeline.clone();
    assert_eq!(a.workspace.interactive.media.clips.len(), clips + 1);
    assert_ne!(split, original);
    a.handle_event(Event::Undo).unwrap();
    assert_eq!(a.timeline_view.timeline, original);
    assert_eq!(a.workspace.interactive.media.clips.len(), clips);
    a.handle_event(Event::Redo).unwrap();
    assert_eq!(a.timeline_view.timeline, split);
    assert_eq!(a.workspace.interactive.media.clips.len(), clips + 1);

    // Ctrl+S saves the level from the Model view.
    a.handle_event(Event::FunctionKey(1)).unwrap();
    a.last_level_status.clear();
    a.handle_event(Event::SaveLevel).unwrap();
    let saved = a
        .last_level_status
        .strip_prefix("saved ")
        .unwrap_or_else(|| panic!("Ctrl+S did not save: {:?}", a.last_level_status));
    assert!(std::path::Path::new(saved).is_file(), "{saved}");
}
