//! Exercise the actual 20-panel benchmark providers and their saved perspectives.
#[path = "../examples/common/demo_panels.rs"]
mod demo_panels;
use demo_panels::{DemoCore, bench_inputs, register_demo_workspace};
use editor_shell::dock::RATIO_SCALE;
use editor_shell::frame::{RealClock, run_frame};
use editor_shell::mode::Workspace;
use editor_shell::paint::Framebuffer;
use editor_shell::protocol::DrawCmd;
use editor_shell::{atlas, layout_file};
use std::collections::BTreeMap;

fn render(ws: &mut Workspace, core: &mut DemoCore) -> Framebuffer {
    let atlas = atlas::load(include_bytes!("fixtures/atlas_box_8x16_v1.pgm")).unwrap();
    let mut fb = Framebuffer::new(1920, 1080);
    let inputs = bench_inputs(ws, 42, 1920, 1080, -120);
    let report = run_frame(ws, core, &atlas, &mut fb, &RealClock::new(), &inputs).unwrap();
    assert_eq!(
        (
            report.panels_painted,
            report.failed_panels,
            report.dormant_panels
        ),
        (20, 0, 0)
    );
    fb
}

#[test]
fn benchmark_has_the_documented_panel_mix_and_workload() {
    let ws = register_demo_workspace(20, 1);
    let core = DemoCore::new(1);
    assert_eq!(core.edges.len(), 1000);
    assert_eq!(core.objects[&core.selected.unwrap()].len(), 200);
    assert_eq!(core.outliner_names.len(), 10000);
    assert_eq!(core.logs.len(), 10000);
    assert_eq!(ws.layout.perspectives.len(), 3);
    for (mode, tree) in &ws.layout.perspectives {
        let mut counts = BTreeMap::new();
        for (id, _) in tree.rects(1920, 1080).unwrap() {
            let kind = &tree.find_panel(id).unwrap().kind;
            let key = kind.strip_prefix(&format!("{mode}.")).unwrap();
            *counts.entry(key).or_insert(0) += 1;
        }
        println!("mode={mode} visible={counts:?}");
        assert_eq!(
            counts,
            BTreeMap::from([
                ("viewport", 4),
                ("inspector", 4),
                ("outliner", 4),
                ("log", 4),
                ("toolbar", 2),
                ("timeline", 2)
            ])
        );
    }
}

fn first_lines(ws: &mut Workspace, core: &DemoCore) -> Vec<Vec<u8>> {
    let tree = ws.layout.active_tree().unwrap();
    let mut lines = Vec::new();
    for (id, r) in tree.rects(1920, 1080).unwrap() {
        let kind = &tree.find_panel(id).unwrap().kind;
        if kind.ends_with(".log") {
            let list = ws
                .providers
                .get_mut(kind)
                .unwrap()
                .safe_draw(id, core, r)
                .unwrap();
            let DrawCmd::Glyphs { cells, .. } = &list.commands[0] else {
                panic!("log missing glyphs")
            };
            lines.push(cells.clone());
        }
    }
    lines
}

#[test]
fn benchmark_scrolls_every_log_one_row_per_frame() {
    let mut ws = register_demo_workspace(20, 1);
    let mut core = DemoCore::new(1);
    for mode in ["model", "engine", "render"] {
        ws.switch_mode(mode).unwrap();
        for row in 1..=2 {
            render(&mut ws, &mut core);
            let lines = first_lines(&mut ws, &core);
            println!(
                "mode={mode} row={row} actual={:?}",
                std::str::from_utf8(&lines[0]).unwrap()
            );
            assert!(lines.iter().all(|text| text == core.logs[row].as_bytes()));
            assert_eq!(lines.len(), 4);
        }
    }
}

#[test]
fn restored_workspace_replays_geometry_state_and_rendering_in_all_modes() {
    let mut ws = register_demo_workspace(20, 1);
    let mut core = DemoCore::new(1);
    let pristine = ws.layout.clone();
    for (i, (_, tree)) in ws.layout.perspectives.iter_mut().enumerate() {
        let first = RATIO_SCALE / 2 + 1000 * (i as u32 + 1);
        tree.resize(&[], vec![first, RATIO_SCALE - first]).unwrap();
        let id = tree.panel_ids()[0];
        tree.find_panel_mut(id).unwrap().state = vec![0, 255, 0x80, i as u8, 10];
        assert_eq!(tree.rects(1920, 1080).unwrap().len(), 20);
    }
    ws.switch_mode("engine").unwrap();
    let text = layout_file::save(&ws.layout);
    let mut restored = register_demo_workspace(20, 1);
    assert_ne!(restored.layout, ws.layout);
    layout_file::load_into(&mut restored.layout, &text).unwrap();
    assert_eq!(restored.layout, ws.layout);
    assert_eq!(layout_file::save(&restored.layout), text);
    let corrupt = text.replacen("schema=1", "schema=999", 1);
    assert!(layout_file::load_into(&mut restored.layout, &corrupt).is_err());
    assert_eq!(restored.layout, ws.layout);
    let mut other = DemoCore::new(1);
    for mode in ["engine", "render", "model"] {
        ws.switch_mode(mode).unwrap();
        restored.switch_mode(mode).unwrap();
        let rects = |ws: &Workspace| ws.layout.active_tree().unwrap().rects(1920, 1080).unwrap();
        assert_ne!(
            rects(&ws),
            pristine
                .perspective(mode)
                .unwrap()
                .rects(1920, 1080)
                .unwrap()
        );
        assert_eq!(rects(&ws), rects(&restored));
        let a = render(&mut ws, &mut core);
        let b = render(&mut restored, &mut other);
        let mismatches = a
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.pixels.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count();
        println!(
            "mode={mode} bytes={} pixels={} framebuffer={:016x} mismatches={mismatches}",
            text.len(),
            a.pixels.len() / 4,
            a.hash_fnv1a64()
        );
        assert_eq!(a.pixels.len(), 1920 * 1080 * 4);
        assert_eq!(b.pixels.len(), a.pixels.len());
        assert_eq!(mismatches, 0);
    }
}

#[test]
fn live_log_positions_roundtrip_as_independent_panel_state() {
    use std::io::Write;
    let mut ws = register_demo_workspace(20, 1);
    let core = DemoCore::new(1);
    for mode in ["model", "render", "engine"] {
        ws.switch_mode(mode).unwrap();
        let inputs = bench_inputs(&ws, 42, 1920, 1080, -120);
        let tree = ws.layout.active_tree().unwrap();
        let logs: Vec<_> = tree
            .rects(1920, 1080)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| tree.find_panel(*id).unwrap().kind.ends_with(".log"))
            .collect();
        for (i, id) in logs.iter().enumerate() {
            let kind = &tree.find_panel(*id).unwrap().kind;
            let (_, wheel) = inputs
                .iter()
                .find(|(target, _)| *target == Some(*id))
                .unwrap();
            for _ in 0..=i {
                ws.providers
                    .get_mut(kind)
                    .unwrap()
                    .safe_on_input(*id, wheel)
                    .unwrap();
            }
        }
    }
    let text = demo_panels::save_demo_layout(&ws);
    let path = demo_panels::resolve_scratch_output(&format!(
        "edited-layout-{}-{}.txt",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::File::create_new(&path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    let bytes = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(&path).unwrap();

    let mut restored = register_demo_workspace(20, 1);
    demo_panels::load_demo_layout(&mut restored, &bytes).unwrap();
    assert_eq!(restored.registry.active_mode(), Some("engine"));
    assert_eq!(restored.layout.active_mode, "engine");
    assert_eq!(demo_panels::save_demo_layout(&restored), text);
    assert!(
        demo_panels::load_demo_layout(&mut restored, &text.replace("schema=1", "schema=99"))
            .is_err()
    );
    for mode in ["engine", "model", "render"] {
        restored.switch_mode(mode).unwrap();
        let lines = first_lines(&mut restored, &core);
        assert_eq!(lines.len(), 4);
        for (i, line) in lines.iter().enumerate() {
            assert_eq!(line, core.logs[i + 1].as_bytes());
        }
        println!(
            "mode={mode} disk_bytes={} restored_rows=1,2,3,4",
            bytes.len()
        );
    }
}

#[test]
fn each_provider_submits_the_documented_workload() {
    let mut ws = register_demo_workspace(20, 1);
    let core = DemoCore::new(1);
    for mode in ["model", "render", "engine"] {
        ws.switch_mode(mode).unwrap();
        let tree = ws.layout.active_tree().unwrap();
        let mut views = 0;
        let mut inspectors = 0;
        for (id, r) in tree.rects(1920, 1080).unwrap() {
            let kind = &tree.find_panel(id).unwrap().kind;
            let border = ws.theme.border_width.max(1);
            let header = ws.theme.header_height.clamp(16, 24);
            let r = editor_shell::dock::Rect {
                x: r.x + border,
                y: r.y + header,
                w: r.w - 2 * border,
                h: r.h - header - border,
            };
            let list = ws
                .providers
                .get_mut(kind)
                .unwrap()
                .safe_draw(id, &core, r)
                .unwrap();
            let rows = list
                .commands
                .iter()
                .filter(|c| matches!(c, DrawCmd::Glyphs { .. }))
                .count();
            let lines = list
                .commands
                .iter()
                .filter(|c| matches!(c, DrawCmd::Line { .. }))
                .count();
            match kind.split_once('.').unwrap().1 {
                "viewport" => {
                    assert_eq!(lines, 1000, "{kind} {id:?} truncated the wireframe");
                    views += 1;
                }
                "inspector" => {
                    assert_eq!(rows, 200, "{kind} {id:?} incomplete inspector");
                    inspectors += 1;
                }
                "outliner" | "log" => assert_eq!(rows, (r.h / 18) as usize),
                "toolbar" => assert_eq!(list.commands.len(), 4),
                "timeline" => assert!(lines >= 8, "timeline tick marks missing"),
                unknown => panic!("unexpected provider {unknown}"),
            }
        }
        assert_eq!((views, inspectors), (4, 4));
        println!(
            "mode={mode} viewport_edges={} property_rows={}",
            views * 1000,
            inspectors * 200
        );
    }
}
