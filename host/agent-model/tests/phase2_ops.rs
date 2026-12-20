//! Phase 2 operations end to end: fillet/chamfer via selectors, bore, on/align placement,
//! mirror and linear/radial patterns on the brep (OCCT and faceted) and mesh kernels, with
//! strict rollback on failure.

mod common;

use std::f64::consts::PI;

use agent_model::kernel::occt;
use agent_model::{BrepBackend, ErrorCode, EvalOptions, ModelSession};
use common::{backends, session};

fn run(s: &mut ModelSession, code: &str) {
    s.eval(code, &EvalOptions::default())
        .unwrap_or_else(|e| panic!("{code}\n-> {e}"));
}

fn vol(s: &ModelSession, part: &str) -> f64 {
    s.part(part).unwrap().summary.volume_mm3
}

fn bbox(s: &ModelSession, part: &str) -> ([f64; 3], [f64; 3]) {
    let p = &s.part(part).unwrap().summary;
    (p.bbox_min, p.bbox_max)
}

fn close(a: f64, b: f64, rel: f64) -> bool {
    (a - b).abs() <= rel * b.abs().max(1.0)
}

/// All brep backends plus the mesh kernel (`kernel mesh` prefix).
fn kernels() -> Vec<(BrepBackend, &'static str)> {
    let mut v: Vec<(BrepBackend, &str)> = backends().into_iter().map(|b| (b, "")).collect();
    v.push((BrepBackend::Faceted, "kernel mesh\n"));
    v
}

#[test]
fn fillet_and_chamfer_by_selector() {
    for b in backends() {
        let mut s = session(b);
        run(&mut s, "plate = box(80, 50, 8)");
        let v0 = vol(&s, "plate");
        run(&mut s, "f = plate | fillet(r=2, edges=vertical)");
        // Each convex vertical edge loses (r^2 - pi r^2 / 4) * h.
        let want = v0 - 4.0 * (4.0 - PI) * 8.0;
        assert!(
            close(vol(&s, "f"), want, 2e-3),
            "{b:?}: {} vs {want}",
            vol(&s, "f")
        );
        let f = s.part("f").unwrap();
        assert!(f.features.contains(&"fillet".to_string()));
        assert!(f.summary.faces > 6, "{b:?} fillet faces added");
        // The fillet faces are selectable afterwards.
        let sel = agent_model::inspect::inspect(
            &s,
            &agent_model::InspectRequest {
                what: Some("select".into()),
                part: Some("f".into()),
                selector: Some("fillet_faces".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(common::get(&sel, &["count"]).as_i64(), Some(4), "{b:?}");
        // Chamfer the top outer rim: 4 wedges of d^2/2 along the perimeter, minus corner overlap.
        run(&mut s, "c = plate | chamfer(d=1, edges=top.outer_rim)");
        let removed = v0 - vol(&s, "c");
        assert!((removed - 130.0).abs() < 2.0, "{b:?}: removed {removed}");
        // Combined selector in one step.
        run(
            &mut s,
            "both = plate | chamfer(d=0.5, edges=vertical | bottom.outer_rim)",
        );
        assert!(vol(&s, "both") < v0);
    }
}

#[test]
fn blend_failures_roll_back() {
    for b in backends() {
        let mut s = session(b);
        run(&mut s, "plate = box(80, 50, 8)");
        let rev = s.rev();
        let v0 = vol(&s, "plate");
        // Radius larger than the faces it blends: the kernel or the gate rejects it.
        let e = s
            .eval(
                "plate = plate | fillet(r=30, edges=vertical)",
                &EvalOptions::default(),
            )
            .unwrap_err();
        assert!(
            matches!(
                e.code,
                ErrorCode::KernelError | ErrorCode::GateFailed | ErrorCode::BadArgument
            ),
            "{b:?}: {e}"
        );
        assert_eq!(s.rev(), rev, "{b:?}: rolled back");
        assert_eq!(vol(&s, "plate"), v0);
    }
    // Mesh parts have no exact edges.
    let mut s = session(BrepBackend::Faceted);
    run(&mut s, "kernel mesh\nm = box(10, 10, 10)");
    let e = s
        .eval(
            "m = m | fillet(r=1, edges=vertical)",
            &EvalOptions::default(),
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::RequiresBrep);
    assert_eq!(e.pos.map(|p| p.line), Some(1));
}

#[test]
fn concave_and_curved_edges() {
    let src = "plate = box(80, 50, 8)\n\
               boss = cylinder(d=24, h=20) | on(plate.top) | align(x, center, plate) | align(y, center, plate)\n\
               part = plate | union(boss)\n";
    // Faceted: concave straight edge (flange wall meets plate top) gains material.
    let mut s = session(BrepBackend::Faceted);
    run(
        &mut s,
        "plate = box(80, 50, 8)\nwall = box(80, 8, 30) | on(plate.top)\nl = plate | union(wall)",
    );
    let v0 = vol(&s, "l");
    run(&mut s, "lf = l | fillet(r=3, edges=near(40, 8, 8))");
    let added = vol(&s, "lf") - v0;
    let want = (9.0 - PI * 9.0 / 4.0) * 80.0;
    // The faceted arc is an inscribed polygon, so a concave fillet adds slightly more than exact.
    assert!(
        added > want && added < 1.05 * want,
        "concave fillet adds {added} vs {want}"
    );
    // Faceted: curved edges are refused with a hint, and nothing changes.
    run(&mut s, src);
    let rev = s.rev();
    let e = s
        .eval(
            "part = part | fillet(r=1.5, edges=feature(\"boss\").base_junction)",
            &EvalOptions::default(),
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Unsupported, "{e}");
    assert!(e.hint.unwrap().contains("OCCT"));
    assert_eq!(s.rev(), rev);
    // OCCT: the boss junction fillet re-resolves after a dimension edit.
    if !occt::available() {
        eprintln!("OCCT unavailable: {:?}", occt::status());
        return;
    }
    for (w, d) in [(80.0, 50.0), (120.0, 70.0)] {
        let mut s = session(BrepBackend::Occt);
        run(
            &mut s,
            &src.replace("box(80, 50, 8)", &format!("box({w}, {d}, 8)")),
        );
        let v0 = vol(&s, "part");
        run(
            &mut s,
            "part = part | fillet(r=1.5, edges=feature(\"boss\").base_junction)",
        );
        let added = vol(&s, "part") - v0;
        // A ring of (r^2 - pi r^2 / 4) cross-section around the boss (radius 12..13.5).
        let section = 2.25 - PI * 2.25 / 4.0;
        let (lo, hi) = (2.0 * PI * 12.0 * section, 2.0 * PI * 13.5 * section);
        assert!(
            added > lo && added < hi,
            "{w}x{d}: {added} not in {lo}..{hi}"
        );
    }
}

#[test]
fn bore_along_cylinder_axis() {
    for (b, prefix) in kernels() {
        let mut s = session(b);
        run(
            &mut s,
            &format!(
                "{prefix}plate = box(80, 50, 8)\n\
                 boss = cylinder(d=24, h=20) | on(plate.top) | align(x, center, plate) | align(y, center, plate)\n\
                 boss = boss | bore(d=10, through=true)"
            ),
        );
        let want = PI * (144.0 - 25.0) * 20.0;
        assert!(
            close(vol(&s, "boss"), want, 0.01),
            "{b:?}{prefix}: {} vs {want}",
            vol(&s, "boss")
        );
        // Blind bore from the top end.
        run(&mut s, "blind = cylinder(d=24, h=20) | bore(d=10, depth=5)");
        let want = PI * 144.0 * 20.0 - PI * 25.0 * 5.0;
        assert!(close(vol(&s, "blind"), want, 0.01), "{b:?}{prefix}");
        // A rotated cylinder bores along its own axis.
        run(
            &mut s,
            "side = cylinder(d=20, h=30) | rotate(y, 90) | bore(d=8, through=true)",
        );
        let want = PI * (100.0 - 16.0) * 30.0;
        assert!(close(vol(&s, "side"), want, 0.01), "{b:?}{prefix}");
        // Through a boss unioned on a plate: the bore goes through both.
        run(
            &mut s,
            "part = plate | union(boss) | bore(d=6, feature=\"boss\", through=true)",
        );
        let want = 80.0 * 50.0 * 8.0 + PI * (144.0 - 25.0) * 20.0 - PI * 9.0 * 8.0;
        assert!(
            close(vol(&s, "part"), want, 0.01),
            "{b:?}{prefix}: {}",
            vol(&s, "part")
        );
        // Errors: no cylinder feature, diameter too large.
        let rev = s.rev();
        let e = s
            .eval(
                "x = plate | bore(d=5, through=true)",
                &EvalOptions::default(),
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::BadArgument);
        let e = s
            .eval(
                "x = boss | bore(d=30, through=true)",
                &EvalOptions::default(),
            )
            .unwrap_err();
        assert!(e.message.contains("not smaller"), "{e}");
        assert_eq!(s.rev(), rev);
    }
}

#[test]
fn on_and_align_place_parts() {
    for (b, prefix) in kernels() {
        let mut s = session(b);
        run(
            &mut s,
            &format!(
                "{prefix}base = box(80, 50, 8, at=(10, 20, 5))\n\
                 boss = cylinder(d=24, h=20) | on(base.top) | align(x, center, base) | align(y, center, base)\n\
                 under = box(10, 10, 4) | on(base.bottom)\n\
                 beside = box(10, 10, 10) | align(x, min, base, to=max) | align(z, min, base.top)\n\
                 at_num = box(2, 2, 2) | align(y, center, 0)"
            ),
        );
        let (lo, hi) = bbox(&s, "boss");
        assert!(
            (lo[2] - 13.0).abs() < 1e-9,
            "{b:?}{prefix}: boss rests on top"
        );
        assert!(
            ((lo[0] + hi[0]) / 2.0 - 50.0).abs() < 1e-6
                && ((lo[1] + hi[1]) / 2.0 - 45.0).abs() < 1e-6
        );
        let (_, hi) = bbox(&s, "under");
        assert!(
            (hi[2] - 5.0).abs() < 1e-9,
            "under hangs from the bottom face"
        );
        let (lo, _) = bbox(&s, "beside");
        assert!((lo[0] - 90.0).abs() < 1e-9 && (lo[2] - 13.0).abs() < 1e-9);
        let (lo, hi) = bbox(&s, "at_num");
        assert!((lo[1] + hi[1]).abs() < 1e-9);
        // on() needs exactly one flat face.
        let e = s
            .eval("x = box(1,1,1) | on(base.sides)", &EvalOptions::default())
            .unwrap_err();
        assert!(e.message.contains("exactly one"), "{e}");
        let e = s
            .eval("x = box(1,1,1) | on(top)", &EvalOptions::default())
            .unwrap_err();
        assert!(e.hint.unwrap().contains("on(base.top)"));
    }
}

#[test]
fn mirror_and_patterns() {
    for (b, prefix) in kernels() {
        let mut s = session(b);
        run(
            &mut s,
            &format!(
                "{prefix}half = box(10, 20, 5, at=(5, 0, 0)) | holes(d=4, at=[(10, 10)])\n\
                 whole = half | mirror(x)\n\
                 only = half | mirror(x, at=20, keep=false)\n\
                 pegs = cylinder(d=4, h=5) | pattern_linear(3, dx=10)\n\
                 ring = cylinder(d=4, h=5, at=(20, 0, 0)) | pattern_radial(6)\n\
                 fan = box(2, 2, 2, at=(10, -1, 0)) | pattern_radial(3, angle=90)"
            ),
        );
        let vh = vol(&s, "half");
        assert!(close(vol(&s, "whole"), 2.0 * vh, 1e-6), "{b:?}{prefix}");
        let (lo, hi) = bbox(&s, "whole");
        assert!((lo[0] + 15.0).abs() < 1e-9 && (hi[0] - 15.0).abs() < 1e-9);
        let (lo, hi) = bbox(&s, "only");
        assert!(
            (lo[0] - 25.0).abs() < 1e-9 && (hi[0] - 35.0).abs() < 1e-9,
            "{b:?}{prefix}"
        );
        assert!(close(vol(&s, "only"), vh, 1e-6));
        // Polygonal kernels approximate circles (24+ segments): 2% tolerance.
        let vp = vol(&s, "pegs");
        assert!(close(vp, 3.0 * PI * 4.0 * 5.0, 0.02), "{b:?}{prefix}: {vp}");
        assert!((bbox(&s, "pegs").1[0] - 22.0).abs() < 1e-6);
        assert!(close(vol(&s, "ring"), 6.0 * PI * 4.0 * 5.0, 0.02));
        let (lo, hi) = bbox(&s, "ring");
        assert!(
            (lo[0] + 22.0).abs() < 1e-6 && (hi[0] - 22.0).abs() < 1e-6,
            "{b:?}{prefix}"
        );
        assert!(close(vol(&s, "fan"), 24.0, 1e-6));
        let (_, hi) = bbox(&s, "fan");
        assert!(
            (hi[1] - 12.0).abs() < 1e-6,
            "{b:?}{prefix}: last copy at 90 deg"
        );
        // Mirrored features stay selectable: two copies of the hole.
        let sel = agent_model::inspect::inspect(
            &s,
            &agent_model::InspectRequest {
                what: Some("select".into()),
                part: Some("whole".into()),
                selector: Some("bore".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            common::get(&sel, &["count"]).as_i64(),
            Some(2),
            "{b:?}{prefix}"
        );
        // Bad counts fail closed.
        let e = s
            .eval(
                "x = half | pattern_linear(1, dx=5)",
                &EvalOptions::default(),
            )
            .unwrap_err();
        assert!(e.message.contains("2..=64"), "{e}");
        let e = s
            .eval("x = half | pattern_linear(3)", &EvalOptions::default())
            .unwrap_err();
        assert!(e.message.contains("zero"), "{e}");
    }
}

#[test]
fn occt_mirror_replays_fillets() {
    if !occt::available() {
        eprintln!("OCCT unavailable: {:?}", occt::status());
        return;
    }
    let mut s = session(BrepBackend::Occt);
    // Rotated by 15 degrees the box stays in x > 0, so `a` and its x mirror do not overlap.
    run(
        &mut s,
        "a = box(20, 10, 6, at=(4, 0, 0)) | fillet(r=1, edges=vertical) | rotate(z, 15)\n\
         m = a | mirror(y, at=-3, keep=false)\n\
         b = a | mirror(x)",
    );
    assert!(close(vol(&s, "m"), vol(&s, "a"), 1e-6));
    assert!(close(vol(&s, "b"), 2.0 * vol(&s, "a"), 1e-6));
    let (lo, hi) = bbox(&s, "a");
    let (mlo, mhi) = bbox(&s, "m");
    assert!((mlo[1] - (-6.0 - hi[1])).abs() < 1e-6 && (mhi[1] - (-6.0 - lo[1])).abs() < 1e-6);
}

/// Edges an `inspect what=select` call reports for `sel` on `part`.
fn selected(s: &ModelSession, part: &str, sel: &str) -> i64 {
    let v = agent_model::inspect::inspect(
        s,
        &agent_model::InspectRequest {
            what: Some("select".into()),
            part: Some(part.into()),
            selector: Some(sel.into()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("select {sel}: {e}"));
    common::get(&v, &["count"]).as_i64().unwrap()
}

#[test]
fn near_blends_exactly_the_selected_edges() {
    for b in backends() {
        let mut s = session(b);
        run(&mut s, "b = box(10, 10, 10)");
        let sel = "near(5, 0, 0, tol=8)";
        // Midpoints of the four neighbouring edges are ~7.07 mm away, inside tol, but only the
        // edge through the point is nearest.
        assert_eq!(selected(&s, "b", sel), 1, "{b:?}");
        let v0 = vol(&s, "b");
        run(&mut s, &format!("f = b | fillet(r=1, edges={sel})"));
        let want = v0 - (1.0 - PI / 4.0) * 10.0;
        assert!(
            close(vol(&s, "f"), want, 2e-3),
            "{b:?}: {} vs {want} (one edge)",
            vol(&s, "f")
        );
        run(&mut s, &format!("c = b | chamfer(d=1, edges={sel})"));
        let want = v0 - 0.5 * 10.0;
        assert!(
            close(vol(&s, "c"), want, 2e-3),
            "{b:?}: {} vs {want} (one edge)",
            vol(&s, "c")
        );
    }
}

#[test]
fn room_check_accepts_blends_across_cutouts() {
    for b in backends() {
        let mut s = session(b);
        // U-bracket: the inner slot walls face away from each other across the gap.
        run(
            &mut s,
            "u = box(40, 30, 10) | cut(box(20, 20, 12, at=(10, 10, -1)))",
        );
        let v0 = vol(&s, "u");
        run(&mut s, "uf = u | fillet(r=1, edges=top.outer_rim)");
        assert!(
            vol(&s, "uf") < v0,
            "{b:?}: U-bracket fillet removed material"
        );
        // Plate with a rectangular through-hole: the hole walls face away from each other.
        run(
            &mut s,
            "p = box(40, 40, 10) | cut(box(10, 10, 12, at=(15, 15, -1)))",
        );
        let v0 = vol(&s, "p");
        run(&mut s, "pc = p | chamfer(d=0.5, edges=top_rim)");
        assert!(
            vol(&s, "pc") < v0,
            "{b:?}: through-hole chamfer removed material"
        );
    }
}

#[test]
fn room_check_rejects_oversized_blends_on_every_backend() {
    for b in backends() {
        let mut s = session(b);
        run(&mut s, "plate = box(80, 50, 8)");
        let rev = s.rev();
        // Two opposite edges of a 50 mm face cannot both take a 30 mm fillet; the room check
        // (not the kernel) must say so on OCCT as well as faceted.
        let e = s
            .eval(
                "plate = plate | fillet(r=30, edges=top.outer_rim)",
                &EvalOptions::default(),
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::BadArgument, "{b:?}: {e}");
        assert!(e.message.contains("mm is free"), "{b:?}: {e}");
        assert_eq!(s.rev(), rev, "{b:?}: rolled back");
        // Across a cutout the opposite walls do not compete, but a wall still needs room.
        run(
            &mut s,
            "u = box(40, 30, 10) | cut(box(20, 20, 12, at=(10, 10, -1)))",
        );
        let e = s
            .eval(
                "u = u | fillet(r=12, edges=top.outer_rim)",
                &EvalOptions::default(),
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::BadArgument, "{b:?}: {e}");
    }
}

#[test]
fn room_check_accepts_concave_straight_edge_blends() {
    // Explicit backends: `BrepBackend::Occt` errors instead of falling back to faceted.
    let mut bs = vec![BrepBackend::Faceted];
    if occt::available() {
        bs.push(BrepBackend::Occt);
    } else {
        eprintln!("OCCT unavailable: {:?}", occt::status());
    }
    for b in bs {
        let mut s = session(b);
        // L-bracket: the inner plate/wall edge is concave; a blend there adds material.
        run(
            &mut s,
            "plate = box(80, 50, 8)\nwall = box(80, 8, 30) | on(plate.top)\nl = plate | union(wall)",
        );
        let v0 = vol(&s, "l");
        run(&mut s, "lf = l | fillet(r=3, edges=near(40, 8, 8))");
        let want = v0 + (1.0 - PI / 4.0) * 9.0 * 80.0;
        assert!(
            close(vol(&s, "lf"), want, 2e-3),
            "{b:?}: L fillet {} vs {want}",
            vol(&s, "lf")
        );
        run(&mut s, "lc = l | chamfer(d=2, edges=near(40, 8, 8))");
        let want = v0 + 0.5 * 4.0 * 80.0;
        assert!(
            close(vol(&s, "lc"), want, 2e-3),
            "{b:?}: L chamfer {} vs {want}",
            vol(&s, "lc")
        );
        // Rib on a plate: its two concave base edges face away from each other, so the rib
        // width (4 mm) does not limit a 3 mm fillet on both.
        run(
            &mut s,
            "p = box(40, 40, 10)\nr = box(4, 20, 10, at=(18, 10, 10))\npr = p | union(r)",
        );
        let v0 = vol(&s, "pr");
        run(
            &mut s,
            "prf = pr | fillet(r=3, edges=near(18, 20, 10) | near(22, 20, 10))",
        );
        let want = v0 + 2.0 * (1.0 - PI / 4.0) * 9.0 * 20.0;
        assert!(
            close(vol(&s, "prf"), want, 2e-3),
            "{b:?}: rib fillet {} vs {want}",
            vol(&s, "prf")
        );
    }
}
