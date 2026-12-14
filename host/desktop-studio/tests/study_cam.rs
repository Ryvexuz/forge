use desktop_studio::{DesktopStudioApp, viewport::rgb, win32_host::HostEvent};
use std::{fs, path::PathBuf};

fn work(label: &str) -> PathBuf {
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = foundation::native::resolve_scratch_dir(None)
        .join(format!("CAM {label} {} {id}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn studio_preview_and_export_share_the_actual_profile() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.run_script_text("switch_mode cad\nstudy_new").unwrap();
    app.handle_event(HostEvent::ViewportPointerDown {
        x: 60,
        y: 530,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert_eq!(app.mode_status, "CAM simulation r1");
    app.step_and_render().unwrap();
    let dir = work("profile");
    let frame = app.framebuffer();
    let pixel = |x: usize, y: usize| frame.pixels()[y * frame.width() + x];
    assert_eq!(pixel(800, 248), rgb(50, 133, 120));
    assert_eq!(pixel(800, 211), rgb(83, 99, 119));
    assert_eq!(pixel(800, 215), rgb(255, 171, 88));
    assert_eq!(pixel(800, 344), rgb(50, 133, 120));
    assert_eq!(pixel(386, 344), rgb(83, 99, 119));
    assert_eq!(pixel(391, 344), rgb(15, 20, 29));
    let rgba = frame
        .pixels()
        .iter()
        .flat_map(|p| {
            let [b, g, r, a] = p.to_le_bytes();
            [r, g, b, a]
        })
        .collect::<Vec<u8>>();
    fs::write(
        dir.join("preview.png"),
        mediaio::export_rgba_png_bytes(1280, 720, &rgba).unwrap(),
    )
    .unwrap();
    let first = dir.join("simulation 1");
    let export = format!("study_cam_export {}", first.display());
    let verify = format!("study_cam_verify {}", first.display());
    app.run_script_text(&export).unwrap();
    assert!(app.run_script_text(&export).is_err());
    app.run_script_text(&verify).unwrap();
    let p = app.study_project().unwrap();
    let data = p.encode().unwrap();
    let digest = asset_db::sha256_hex(&data);
    assert_eq!(fs::read(first.join("study.bs")).unwrap(), data);
    assert_eq!(fs::read(first.join("part.step")).unwrap(), p.step_bytes());
    for name in ["drawing.svg", "simulation.nc.txt", "manifest.txt"] {
        let s = fs::read_to_string(first.join(name)).unwrap();
        for tag in ["rail r1", "SIMULATION ONLY - NOT FOR MACHINERY", &digest] {
            assert!(s.contains(tag), "missing {tag} in {name}");
        }
    }
    let nc = fs::read_to_string(first.join("simulation.nc.txt")).unwrap();
    let path = cam::parse_gcode_rs274(&nc).unwrap();
    assert!(path.absolute_mode && path.metric_mm && path.has_program_end);
    let mut corners = 0;
    for mv in path.moves {
        if let cam::ToolMove::Linear { x, y, z, .. } = mv {
            assert!((9.0..=1015.).contains(&x) && (9.0..=95.).contains(&y));
            if z == -120. && [9., 1015.].contains(&x) && [9., 95.].contains(&y) {
                corners += 1;
            }
        }
    }
    assert_eq!(corners, 4);
    app.run_script_text("study_edit 850.25 65.5 85 1.125 cantilever aluminum")
        .unwrap();
    let second = dir.join("simulation 2");
    let export2 = format!("study_cam_export {}", second.display());
    assert!(app.run_script_text(&export2).is_err());
    assert!(!second.exists());
    app.run_script_text("study_cam 9.25 15.5").unwrap();
    assert!(app.run_script_text(&verify).is_err());
    app.run_script_text(&export2).unwrap();
    let reopened = format!(
        "switch_mode cad\nstudy_open {}\nstudy_cam 9.25 15.5\nstudy_cam_verify {}",
        second.join("study.bs").display(),
        second.display()
    );
    let mut fresh = DesktopStudioApp::new_cpu_preview();
    fresh.run_script_text(&reopened).unwrap();
    assert_eq!(
        fresh.study_project().unwrap().spec().dims_mm,
        [850.25, 65.5, 85.]
    );
    println!(
        "verified two profiles, first project {digest}, {}",
        dir.display()
    );
}

#[test]
fn wrong_units_bounds_stale_and_substituted_jobs_are_refused() {
    let dir = work("negative").join("job");
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert!(app.run_script_text("study_cam").is_err());
    app.run_script_text("switch_mode cad\nstudy_new\nstudy_cam")
        .unwrap();
    for setup in [
        "study_cam 8",
        "study_cam 7.99 12",
        "study_cam 10 16.001",
        "study_cam 10 10.0001",
        "study_cam NaN 12",
        "study_cam 12 12 inches",
    ] {
        let err = app
            .run_script_text(setup)
            .err()
            .expect("accepted invalid setup");
        println!("rejected {setup} -> {err}");
        assert!(
            app.run_script_text(&format!("study_cam_export {}", dir.display()))
                .is_err()
        );
        assert!(!dir.exists());
    }
    assert!(app.export_cad_gcode_to_scratch().is_err());
    assert!(app.export_cad_step_to_scratch().is_err());
    assert!(app.export_cad_stl_to_scratch().is_err());
    assert!(app.load_parametric_cad_to_visbuffer().is_err());
    let verify = format!("study_cam_verify {}", dir.display());
    app.run_script_text(&format!(
        "study_cam 8 16\nstudy_cam_export {}",
        dir.display()
    ))
    .unwrap();
    for file in [
        "simulation.nc.txt",
        "drawing.svg",
        "part.step",
        "study.bs",
        "manifest.txt",
    ] {
        let path = dir.join(file);
        let original = fs::read(&path).unwrap();
        let mut altered = original.clone();
        let index = if file == "simulation.nc.txt" {
            altered.windows(3).position(|w| w == b"G21").unwrap() + 2
        } else {
            altered.len() / 2
        };
        altered[index] ^= 1;
        fs::write(&path, &altered).unwrap();
        let reason = app
            .run_script_text(&verify)
            .err()
            .expect("accepted corrupted artifact");
        assert!(reason.contains(file));
        println!("rejected {file} -> {reason}");
        fs::write(path, original).unwrap();
    }
    app.run_script_text(&verify).unwrap();
    app.run_script_text("study_cam 8 15").unwrap();
    assert!(app.run_script_text(&verify).is_err());
    app.run_script_text("study_cam 8 16").unwrap();
    app.run_script_text(&verify).unwrap();
    fs::write(dir.join("older.svg"), "unrelated").unwrap();
    let error = app
        .run_script_text(&verify)
        .err()
        .expect("accepted unrelated file");
    assert!(error.contains("older.svg"), "{error}");
    app.run_script_text("study_edit 1000.0001 80 120 0.75 cantilever aluminum")
        .unwrap();
    let err = app
        .run_script_text("study_cam")
        .err()
        .expect("accepted off-grid geometry");
    assert!(err.contains("0.001 mm"), "{err}");
}
