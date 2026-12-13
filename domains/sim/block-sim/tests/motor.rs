use block_sim::motor::{MotorDiagram, PERIOD_S, STEPS, Scope, Tuning};

// Closed form of x' = Ax + [0,100v] for one held tick.
// A = [[-2,50],[-10,-100]], (A+51I)^2 = 1901 I.
fn compare(diagram: &MotorDiagram) {
    let trace = diagram.run().unwrap();
    assert_eq!(trace.samples.len(), 4001);
    let Tuning {
        target_rad_s: target,
        kp,
        ki,
        kd,
    } = diagram.tuning();
    let d = 1901_f64.sqrt();
    let decay = (-0.051_f64).exp();
    let (a, b) = (decay * (d * 0.001).cosh(), decay * (d * 0.001).sinh() / d);
    let (mut w, mut i, mut previous, mut area) = (0., 0., 0., 0.);
    let mut peak = 0.0_f64;
    for (k, s) in trace.samples.iter().enumerate() {
        let e = target - w;
        let raw = kp * e + ki * area + kd * (e - previous) * 1000.;
        let drive = raw.clamp(-48., 48.);
        let expected = match diagram.scope() {
            Scope::Speed => w,
            Scope::Error => e,
            Scope::Voltage => drive,
        };
        assert!((s.t_s - k as f64 / 1000.).abs() < 1e-14);
        for diff in [
            s.error_rad_s - e,
            s.current_a - i,
            s.speed_rad_s - w,
            s.voltage_v - drive,
            s.scope - expected,
        ] {
            assert!(diff.abs() < 1e-6, "tick {k}, delta {diff}");
            peak = peak.max(diff.abs());
        }
        if raw.abs() < 48. || raw * e <= 0. {
            area += 0.001 * e;
        }
        previous = e;
        let (ws, is) = (drive / 0.14, drive / 3.5);
        (w, i) = (
            ws + (a + 49. * b) * (w - ws) + 50. * b * (i - is),
            is - 10. * b * (w - ws) + (a - 49. * b) * (i - is),
        );
    }
    println!(
        "scope={:?} target={target} samples={} peak_delta={peak:.10} overshoot={} steady={} settle_s={} final_w={}",
        diagram.scope(),
        trace.samples.len(),
        trace.overshoot,
        trace.steady_error,
        trace.settled_s,
        trace.samples[STEPS].speed_rad_s
    );
    assert!(trace.steady_error < 0.005 && trace.overshoot < 0.1 && trace.settled_s < 3.5);
    assert_eq!(trace.samples[STEPS].t_s, 4.);
    assert_eq!(trace.samples[1].t_s, PERIOD_S);
}

#[test]
fn all_scope_wires_match_exact_sampled_plant() {
    let mut d = MotorDiagram::new().unwrap();
    assert_eq!(d.scope(), Scope::Speed);
    compare(&d);
    assert!((d.run().unwrap().settled_s - 1.055).abs() < 1e-12);
    d.tune(Tuning {
        target_rad_s: 120.,
        kp: 1.4,
        ki: 2.,
        kd: 0.015,
    })
    .unwrap();
    d.connect(Scope::Voltage).unwrap();
    let text = d.write().unwrap();
    assert!(text.contains("3.voltage,5.signal\n"));
    compare(&MotorDiagram::open(&text).unwrap());
    d.connect(Scope::Error).unwrap();
    let text = d.write().unwrap();
    assert!(text.contains("2.out,5.signal\n"));
    compare(&MotorDiagram::open(&text).unwrap());
}

#[test]
fn invalid_edits_links_and_cycles_cannot_replace_state() {
    let mut d = MotorDiagram::new().unwrap();
    let text = d.write().unwrap();
    for (before, after) in [
        ("0.out,2.a\n", ""),
        ("1.current,4.current", "1.speed,4.current"),
        ("1.speed,5.signal", "1.integral,5.signal"),
        ("integral=0", "integral=1"),
        ("value=100", "value=NaN"),
        ("kd=0.02", "kd=0.8"),
        ("motor.drive.v1", "motor.drive.v2"),
    ] {
        assert!(text.contains(before));
        assert!(
            MotorDiagram::open(&text.replace(before, after)).is_err(),
            "{before}"
        );
    }
    let cycle = text.replace("2.out,3.error", "3.voltage,3.error");
    let message = MotorDiagram::open(&cycle).unwrap_err();
    assert!(message.contains("Cycle"), "{message}");
    for bad in [-1., f64::INFINITY, 20., f64::NAN] {
        assert!(
            d.tune(Tuning {
                kp: bad,
                ..d.tuning()
            })
            .is_err()
        );
        assert_eq!(text, d.write().unwrap());
    }
}

#[test]
fn final_speed_alone_cannot_qualify_a_controller() {
    let mut d = MotorDiagram::new().unwrap();
    for (kp, ki, kd, reason) in [
        (0.5, 0.3, 0., "not settled by 4 s"),
        (1.2, 5., 0.1, "peak +11.35%"),
    ] {
        d.tune(Tuning {
            kp,
            ki,
            kd,
            ..d.tuning()
        })
        .unwrap();
        let failure = d.run().unwrap_err();
        println!("tracking rejection kp={kp} ki={ki} kd={kd} {failure}");
        assert!(failure.contains("tracking failed") && failure.contains(reason));
    }
}
