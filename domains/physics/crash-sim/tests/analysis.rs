//! Stage 10: the published Accent and Rio channels, compared with the Stage 6 window.

use crash_sim::analysis::{diff, summarize_file};
use crash_sim::reference;

const WINDOW: f64 = 0.15;
const CFC_SHAPE: f64 = 60.0;
const CFC_INT: f64 = 180.0;
const THRESHOLD: f64 = 20.0;

fn summary(pulse: &str, meta: &str) -> crash_sim::analysis::PulseSummary {
    let m = reference::load_meta(meta).unwrap();
    summarize_file(
        pulse,
        WINDOW,
        CFC_SHAPE,
        CFC_INT,
        THRESHOLD,
        m.speed_kmh / 3.6,
    )
    .unwrap()
}

#[test]
fn published_channels_match_the_reference_numbers() {
    let a = summary("validation/test-a.pulse.csv", "validation/test-a.meta");
    let b = summary("validation/test-b.pulse.csv", "validation/test-b.meta");
    assert!((a.dv_mps - 16.1958).abs() < 0.001, "A dv {}", a.dv_mps);
    assert!((a.peak_mps2 - 502.6).abs() < 0.1, "A peak {}", a.peak_mps2);
    assert!(
        (a.peak_time_s - 0.0314).abs() < 1.0e-4,
        "A peak time {}",
        a.peak_time_s
    );
    assert!(
        (a.duration_s - 0.0748).abs() < 1.0e-4,
        "A duration {}",
        a.duration_s
    );
    assert!((a.olc_mps2 - 347.8).abs() < 0.1, "A olc {}", a.olc_mps2);
    assert!((b.dv_mps - 16.1451).abs() < 0.001, "B dv {}", b.dv_mps);
    assert!((b.peak_mps2 - 501.2).abs() < 0.1, "B peak {}", b.peak_mps2);
    assert!(
        (b.peak_time_s - 0.0311).abs() < 1.0e-4,
        "B peak time {}",
        b.peak_time_s
    );
    assert!(
        (b.duration_s - 0.0795).abs() < 1.0e-4,
        "B duration {}",
        b.duration_s
    );
    assert!((b.olc_mps2 - 321.4).abs() < 0.1, "B olc {}", b.olc_mps2);

    let d = diff(a, b).unwrap();
    assert!((d.dv - (a.dv_mps - b.dv_mps) / b.dv_mps).abs() < 1.0e-12);
    assert!(
        d.dv.abs() < 0.01,
        "the two delta-v values diverged: {}",
        d.dv
    );
    assert!(d.peak.abs() < 0.02, "the two peaks diverged: {}", d.peak);
}

#[test]
fn a_missing_pulse_is_refused() {
    let err = summarize_file(
        "validation/no-such-pulse.csv",
        WINDOW,
        CFC_SHAPE,
        CFC_INT,
        THRESHOLD,
        15.0,
    );
    assert!(err.is_err());
}
