//! Identify the actual engine for each body and the method for each pair.
//! Automatic fallback is deliberately absent from this coverage matrix.
mod common;

use agent_model::{
    BrepBackend, ContactKind, ContactOptions, ErrorCode, EvalOptions, ModelSession,
    contacts::classify,
    kernel::{Engine, faceted, occt},
};
use brep_kernel::occt_native::{OcctShape, StepWriteSchema};
use common::session;
use std::process::Command;

fn close(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "expected {expected} within {tolerance}, got {actual}"
    );
}

fn eval(model: &mut ModelSession, source: &str) {
    model
        .eval(source, &EvalOptions::default())
        .unwrap_or_else(|error| panic!("{source}\n{error}"));
}

fn check_plate(backend: BrepBackend, engine: Engine) {
    let mut model = session(backend);
    let units = if engine == Engine::Mesh {
        "kernel mesh"
    } else {
        "kernel brep"
    };
    // Four repetitions cancel both the rotation and the translation. The thin
    // axis is intentionally smaller than 1 mm. All coordinates below are mm.
    let mut script = format!("{units}\nunits in\npanel = box(1, 0.5, 0.02)\nunits mm\n");
    for _ in 0..8 {
        script.push_str("panel = panel | rotate(z, 90) | move(0.125, 0, 0)\n");
    }
    script.push_str("panel = panel | move(1.25, 2.5, 3.75)");
    eval(&mut model, &script);
    let panel = model.part("panel").unwrap();
    assert_eq!(panel.summary.engine, engine);
    assert_eq!(panel.body.engine(), engine);
    let origin = [1.25, 2.5, 3.75];
    let size = [25.4, 12.7, 0.508];
    let volume = size.iter().product::<f64>();
    let area = 2.0 * (size[0] * size[1] + size[0] * size[2] + size[1] * size[2]);
    close(panel.summary.volume_mm3, volume, 1e-5);
    close(panel.summary.area_mm2, area, 1e-5);
    for axis in 0..3 {
        close(panel.summary.bbox_min[axis], origin[axis], 1e-5);
        close(
            panel.summary.bbox_max[axis],
            origin[axis] + size[axis],
            1e-5,
        );
    }

    // Decode the actual binary STL independently of the body's summary.
    let stl = panel.body.stl_bytes().unwrap();
    let n = u32::from_le_bytes(stl[80..84].try_into().unwrap()) as usize;
    assert!(n >= 12);
    assert_eq!(stl.len(), 84 + n * 50);
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut six_volume = 0.0;
    for triangle in stl[84..].chunks_exact(50) {
        let mut points = [[0.0; 3]; 3];
        for (point, xyz) in points.iter_mut().zip(triangle[12..48].chunks_exact(12)) {
            for (k, bytes) in xyz.chunks_exact(4).enumerate() {
                let value = f32::from_le_bytes(bytes.try_into().unwrap()) as f64;
                assert!(value.is_finite());
                point[k] = value;
                lo[k] = lo[k].min(value);
                hi[k] = hi[k].max(value);
            }
        }
        let [a, b, c] = points;
        six_volume += a[0] * (b[1] * c[2] - b[2] * c[1])
            + a[1] * (b[2] * c[0] - b[0] * c[2])
            + a[2] * (b[0] * c[1] - b[1] * c[0]);
    }
    // Binary STL stores coordinates as f32.
    close(six_volume / 6.0, volume, 0.0002);
    for k in 0..3 {
        close(lo[k], origin[k], 2e-6);
        close(hi[k] - lo[k], size[k], 2e-6);
    }

    let step = panel.body.step_bytes(StepWriteSchema::Ap214Is);
    match engine {
        Engine::Occt => {
            let reopened = OcctShape::from_step_bytes(&step.unwrap(), true).unwrap();
            assert_eq!(reopened.file_unit, "millimetre");
            assert_eq!(reopened.root_count, 1);
            assert!(reopened.shape.is_valid().unwrap());
            assert_eq!(reopened.shape.counts().unwrap().solids, 1);
            let mass = reopened.shape.mass_properties().unwrap();
            close(mass.volume_mm3, volume, 1e-5);
            for k in 0..3 {
                close(mass.bbox_min[k], origin[k], 1e-5);
                close(mass.bbox_max[k] - mass.bbox_min[k], size[k], 1e-5);
            }
        }
        Engine::Faceted => {
            let text = String::from_utf8(step.unwrap()).unwrap();
            let config = faceted::faceted_config().unwrap();
            let reopened = brep_kernel::step::import_step_solid(&text, &config)
                .unwrap()
                .solid;
            assert_eq!(reopened.faces().len(), 6);
            assert_eq!(reopened.edges().len(), 12);
            close(reopened.mass_properties().unwrap().volume_mm3, volume, 1e-5);
        }
        Engine::Mesh => assert_eq!(step.unwrap_err().code, ErrorCode::RequiresBrep),
    }
}

fn contacts(backend: BrepBackend, expected: Engine, mixed: bool) {
    let mut model = session(backend);
    eval(&mut model, "units mm\nbase = box(10, 8, 6)");
    let other = if mixed { Engine::Mesh } else { expected };
    if mixed {
        eval(&mut model, "kernel mesh");
    }
    for (x, kind) in [
        (10.125, ContactKind::NearGap),
        (10.0, ContactKind::Contact),
        (9.875, ContactKind::Interfering),
        (8.0, ContactKind::Interfering),
    ] {
        eval(&mut model, &format!("slide = box(5, 4, 2, at=({x}, 1, 1))"));
        assert_eq!(model.part("base").unwrap().body.engine(), expected);
        assert_eq!(model.part("slide").unwrap().body.engine(), other);
        let revision = model.rev();
        let pairs = classify(&model.state().parts, &[], None, &ContactOptions::default()).unwrap();
        assert_eq!(pairs.len(), 1);
        let pair = &pairs[0];
        assert_eq!((&*pair.a, &*pair.b), ("base", "slide"));
        let exact = expected == Engine::Occt && !mixed;
        assert_eq!(pair.method, if exact { "occt" } else { "mesh" }, "{pair:?}");
        assert_eq!(pair.kind, kind, "{backend:?} mixed={mixed} x={x} {pair:?}");
        assert!(!pair.approx, "{pair:?}");
        if kind == ContactKind::Interfering {
            assert_eq!(pair.gap_mm, None);
            assert_eq!(pair.crossings.is_some(), !exact);
            close(
                pair.volume_mm3.expect("box overlap"),
                (10.0 - x) * 4.0 * 2.0,
                1e-5,
            );
        } else {
            assert_eq!(pair.volume_mm3, None);
            close(pair.gap_mm.unwrap(), x - 10.0, 1e-5);
        }
        assert_eq!(model.rev(), revision);
    }
}

#[test]
fn faceted_and_mesh_plate_units_survive_repeated_transforms() {
    check_plate(BrepBackend::Faceted, Engine::Faceted);
    check_plate(BrepBackend::Faceted, Engine::Mesh);
}

#[test]
fn faceted_pairs_and_mixed_mesh_pairs_report_triangle_tests() {
    contacts(BrepBackend::Faceted, Engine::Faceted, false);
    contacts(BrepBackend::Faceted, Engine::Faceted, true);
}

fn require_refusal() {
    let mut model = session(BrepBackend::Occt);
    let revision = model.rev();
    let err = model
        .eval("base = box(10, 8, 6)", &EvalOptions::default())
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::KernelError);
    assert!(err.to_string().contains("OCCT bridge unavailable"), "{err}");
    assert_eq!(model.rev(), revision);
    assert!(model.state().parts.is_empty());
    assert!(model.state().log.is_empty());
}

#[test]
fn forced_occt_records_native_coverage_or_explicit_refusal() {
    match occt::status() {
        Ok(version) => {
            println!("forced OCCT {version}");
            check_plate(BrepBackend::Occt, Engine::Occt);
            contacts(BrepBackend::Occt, Engine::Occt, false);
            contacts(BrepBackend::Occt, Engine::Occt, true);
        }
        Err(reason) => {
            require_refusal();
            println!("OCCT unavailable, refusal verified. Native geometry untested. {reason}");
        }
    }
}

#[test]
fn forced_missing_backend_rejects_brep_and_still_allows_explicit_mesh() {
    const CHILD: &str = "FORGE_TEST_MODEL_MISSING_OCCT";
    if std::env::var_os(CHILD).is_some() {
        assert!(occt::status().is_err());
        require_refusal();
        check_plate(BrepBackend::Occt, Engine::Mesh);
        println!("MISSING_OCCT_REFUSED");
        return;
    }
    // Native availability is cached on first use. Isolate this deliberately
    // absent SDK in its own process so that other tests keep their actual SDK.
    let dir = common::scratch("model-backend-missing");
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "forced_missing_backend_rejects_brep_and_still_allows_explicit_mesh",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("FORGE_OCCT_DIR", dir.join("absent_sdk"))
        .env("FORGE_OCCT_BRIDGE_DIR", dir.join("absent_bridge"))
        .output()
        .unwrap();
    std::fs::remove_dir(&dir).unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success() && stdout.contains("MISSING_OCCT_REFUSED"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
