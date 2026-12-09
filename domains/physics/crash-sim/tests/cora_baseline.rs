//! Baseline ISO 18571 / CORA correlation measurements on frozen Test A (Accent) and
//! Test B (Rio) full-frontal crash scenarios.

use crash_sim::cora::{score_iso18571, CoraConfig, CoraScore};
use crash_sim::pulse::{cfc_filter, delta_v, duration, olc, peak};
use crash_sim::reference::{load_meta, load_pulse, resample_at, Pulse};
use crash_sim::solver_implicit::{ImplicitEuler, M5_TOLERANCES};
use crash_sim::{Config, Sim};
use std::path::PathBuf;

fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

#[derive(Debug)]
struct BaselineEval {
    label: &'static str,
    cora: CoraScore,
    sim_dv: f64,
    ref_dv: f64,
    sim_peak: f64,
    ref_peak: f64,
    sim_dur: f64,
    ref_dur: f64,
    sim_olc: f64,
    ref_olc: f64,
}

fn evaluate_baseline(
    label: &'static str,
    bsn_rel: &str,
    pulse_rel: &str,
    meta_rel: &str,
    use_m5: bool,
) -> BaselineEval {
    let text = std::fs::read_to_string(repo_path(bsn_rel)).expect("read bsn");
    let body = crash_sim::format::parse(&text).expect("parse bsn");
    let refp = load_pulse(&repo_path(pulse_rel)).expect("load pulse");
    let meta = load_meta(&repo_path(meta_rel)).expect("load meta");

    let h = 0.0001_f64;
    let total_s = 0.25_f64;
    let cfg = Config {
        dt: h,
        substeps: 1,
        duration: total_s,
        gravity: 0.0,
        ..Config::default()
    };
    let mut sim = if use_m5 {
        let solver = ImplicitEuler::new(M5_TOLERANCES).expect("ImplicitEuler");
        Sim::from_car_with_solver(cfg, &body, Box::new(solver)).expect("Sim M5")
    } else {
        Sim::from_car(cfg, &body).expect("Sim")
    };
    sim.cfg.dt = h;
    sim.cfg.substeps = 1;

    let sensor: Vec<usize> = body
        .groups
        .iter()
        .find(|g| g.name == "sensor")
        .expect("sensor group")
        .nodes
        .iter()
        .map(|id| body.node_index(*id).expect("sensor node"))
        .collect();
    let group_u = |s: &Sim| -> f64 {
        let (mut p, mut m) = (0.0, 0.0);
        for &i in &sensor {
            p += s.mass[i] * s.vel[i].x;
            m += s.mass[i];
        }
        p / m
    };

    let n_sub = (total_s / h).round() as usize;
    let mut u = Vec::with_capacity(n_sub + 1);
    let mut contact: Option<usize> = None;
    u.push(group_u(&sim));
    for k in 1..=n_sub {
        sim.advance();
        assert!(sim.check().is_ok(), "{label}: unstable at substep {k}");
        u.push(group_u(&sim));
        if contact.is_none()
            && sim.planes[1..]
                .iter()
                .any(|pl| sim.pos.iter().any(|p| (*p - pl.point).dot(pl.normal) <= 1e-9))
        {
            contact = Some(k);
        }
    }
    let kc = contact.expect("wall contact");
    let v0 = u[kc - 1];
    let ref_v0 = meta.speed_kmh / 3.6;

    let n_win = (0.15 / h * (1.0 + 1e-9)).floor() as usize + 1;
    let accel: Vec<f64> = u.windows(2).map(|w| (w[1] - w[0]) / h).collect();
    let s60_all = cfc_filter(&accel, h, 60.0).expect("s60");
    let s180_all = cfc_filter(&accel, h, 180.0).expect("s180");
    let s60 = &s60_all[kc - 1..kc - 1 + n_win];
    let s180 = &s180_all[kc - 1..kc - 1 + n_win];

    let r60_full = Pulse {
        t0: refp.t0,
        dt: refp.dt,
        accel: cfc_filter(&refp.accel, refp.dt, 60.0).expect("r60"),
    };
    let r180_full = Pulse {
        t0: refp.t0,
        dt: refp.dt,
        accel: cfc_filter(&refp.accel, refp.dt, 180.0).expect("r180"),
    };
    let r60 = resample_at(&r60_full, 0.0, h, n_win).expect("resample r60");
    let r180 = resample_at(&r180_full, 0.0, h, n_win).expect("resample r180");

    let cora = score_iso18571(s60, &r60.accel, h, &CoraConfig::default()).expect("cora");
    let (sim_peak, _) = peak(s60, h).expect("s peak");
    let (ref_peak, _) = peak(&r60.accel, h).expect("r peak");

    BaselineEval {
        label,
        cora,
        sim_dv: delta_v(s180, h).expect("s dv"),
        ref_dv: delta_v(&r180.accel, h).expect("r dv"),
        sim_peak,
        ref_peak,
        sim_dur: duration(s60, h, 20.0).expect("s dur").unwrap_or(0.0),
        ref_dur: duration(&r60.accel, h, 20.0).expect("r dur").unwrap_or(0.0),
        sim_olc: olc(s180, h, v0).expect("s olc").unwrap_or(0.0),
        ref_olc: olc(&r180.accel, h, ref_v0).expect("r olc").unwrap_or(0.0),
    }
}

#[test]
fn baseline_iso18571_cora_honest_scores() {
    let a_nb = evaluate_baseline(
        "Test A (Accent) NodeBeam",
        "scenarios/validation_wall.bsn",
        "validation/test-a.pulse.csv",
        "validation/test-a.meta",
        false,
    );
    let a_m5 = evaluate_baseline(
        "Test A (Accent) M5",
        "scenarios/validation_wall_m5.bsn",
        "validation/test-a.pulse.csv",
        "validation/test-a.meta",
        true,
    );
    let b_nb = evaluate_baseline(
        "Test B (Rio) NodeBeam",
        "scenarios/validation_wall_b.bsn",
        "validation/test-b.pulse.csv",
        "validation/test-b.meta",
        false,
    );

    for ev in [&a_nb, &a_m5, &b_nb] {
        eprintln!(
            "{}: {} | dv={:.2}/{:.2} peak={:.1}/{:.1} dur={:.4}/{:.4} olc={:.1}/{:.1}",
            ev.label,
            ev.cora,
            ev.sim_dv,
            ev.ref_dv,
            ev.sim_peak,
            ev.ref_peak,
            ev.sim_dur,
            ev.ref_dur,
            ev.sim_olc,
            ev.ref_olc,
        );
        assert!(ev.cora.iso18571.is_finite() && (0.0..=1.0).contains(&ev.cora.iso18571));
        assert!(ev.cora.cora_composite.is_finite() && (0.0..=1.0).contains(&ev.cora.cora_composite));
        // Baseline 2-stage node-beam/m5 struggles on waveform corridor/slope vs real NHTSA crash
        // (no powertrain lump, no unloading, gravity=0): verify the honest bounded regime.
        assert!(
            ev.cora.iso18571 > 0.35 && ev.cora.iso18571 < 0.85,
            "{}: unexpected baseline ISO 18571 {}",
            ev.label,
            ev.cora.iso18571
        );
    }
}
