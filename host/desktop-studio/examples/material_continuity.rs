//! Run all six application checks with
//! `cargo run -p desktop-studio --example material_continuity`.
//! Append `-- preview` (or another case name) to isolate one path.
//! Exit 1 means a product mismatch. Exit 2 means invalid usage or a failed prerequisite.
#[path = "../tests/material_continuity/fixture.rs"]
mod fixture;

use desktop_studio::{DesktopStudioApp as App, modes_ui::ModeUiAction::ImagePaintStart};
use fixture::{SOURCE, canvas, compare, export};
use std::process::ExitCode;

const CASES: [&str; 6] = [
    "graph",
    "painted",
    "source",
    "export",
    "load-over-edit",
    "preview",
];

fn check(case: &str) -> Result<(), String> {
    if case == "preview" {
        let (source, automatic, manual) = fixture::preview();
        compare(&source, &manual).expect("manual refresh control");
        return compare(&source, &automatic);
    }

    // Each case starts with its own document and files, including when run as a group.
    let dir = fixture::scratch();
    let mut app = App::new();
    let (graph, painted) = fixture::author(&mut app, &dir);
    let settings = (app.proc_graph.blend_factor(), app.proc_graph.solid_luma());
    let saved = dir.join("painted.bssession");
    if case == "load-over-edit" {
        app.execute_mode_ui_action(ImagePaintStart { u: 0.22, v: 0.35 })
            .unwrap();
        assert_ne!(canvas(&app), painted);
        app.load_session_from_path(&saved)?;
        let decoded = export(&mut app, &dir.join("existing.glb"))?;
        compare(&painted, &decoded)?;
        return compare(&painted, canvas(&app));
    }
    drop(app);
    let mut fresh = App::new();
    fresh.paused = true;
    if case == "graph" {
        fresh.load_session_from_path(&dir.join("graph.bssession"))?;
        return compare(&graph, canvas(&fresh));
    }
    fresh.load_session_from_path(&saved)?;
    if settings
        != (
            fresh.proc_graph.blend_factor(),
            fresh.proc_graph.solid_luma(),
        )
    {
        return Err("reloaded different graph parameters".into());
    }
    match case {
        "painted" => compare(&painted, canvas(&fresh)),
        "source" => {
            let record = fresh
                .workspace
                .context
                .doc
                .db
                .get_by_uri(SOURCE)
                .ok_or_else(|| format!("missing asset {SOURCE}"))?;
            compare(&painted, &record.payload)
        }
        "export" => compare(&painted, &export(&mut fresh, &dir.join("fresh.glb"))?),
        _ => unreachable!(),
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() > 1 || args.first().is_some_and(|s| !CASES.contains(&s.as_str())) {
        eprintln!("usage: material_continuity [{}]", CASES.join("|"));
        return ExitCode::from(2);
    }
    let mut status = 0;
    for case in CASES {
        if args.first().is_some_and(|s| s != case) {
            continue;
        }
        match std::panic::catch_unwind(|| check(case)) {
            Ok(Ok(())) => println!("PASS {case}"),
            Ok(Err(reason)) => {
                println!("FAIL {case}: {reason}");
                status = status.max(1);
            }
            Err(_) => {
                eprintln!("ERROR {case}: panic during setup, control or application call");
                status = 2;
            }
        }
    }
    ExitCode::from(status)
}
