use fluids::diagnostics::{CollocatedField, DiagnosticsError, FieldStats, MAX_CELLS, field_stats};

const TOL: f64 = 1e-12;

/// Owned velocity storage, x-fastest, sampled at cell centres.
struct Grid {
    nx: usize,
    ny: usize,
    nz: usize,
    h: f64,
    u: Vec<f64>,
    v: Vec<f64>,
    w: Vec<f64>,
}

impl Grid {
    fn from_fn(
        nx: usize,
        ny: usize,
        nz: usize,
        h: f64,
        f: impl Fn(f64, f64, f64) -> [f64; 3],
    ) -> Self {
        let cells = nx * ny * nz;
        let mut u = Vec::with_capacity(cells);
        let mut v = Vec::with_capacity(cells);
        let mut w = Vec::with_capacity(cells);
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    let p = |i: usize| (i as f64 + 0.5) * h;
                    let [a, b, c] = f(p(x), p(y), p(z));
                    u.push(a);
                    v.push(b);
                    w.push(c);
                }
            }
        }
        Self {
            nx,
            ny,
            nz,
            h,
            u,
            v,
            w,
        }
    }

    fn field(&self) -> CollocatedField<'_> {
        CollocatedField {
            nx: self.nx,
            ny: self.ny,
            nz: self.nz,
            spacing: self.h,
            u: &self.u,
            v: &self.v,
            w: &self.w,
        }
    }

    fn idx(&self, x: usize, y: usize, z: usize) -> usize {
        x + self.nx * (y + self.ny * z)
    }
}

fn assert_close(actual: f64, expected: f64, what: &str) {
    let scale = expected.abs().max(1.0);
    assert!(
        (actual - expected).abs() <= TOL * scale,
        "{what}: expected {expected}, got {actual}"
    );
}

// ---------------------------------------------------------------- operators

#[test]
fn uniform_flow_has_zero_divergence() {
    let g = Grid::from_fn(5, 4, 3, 0.25, |_, _, _| [1.5, -2.0, 0.75]);
    let div = g.field().divergence().unwrap();
    assert_eq!(div.len(), 60);
    for d in div {
        assert_close(d, 0.0, "divergence");
    }
}

#[test]
fn uniform_flow_has_zero_vorticity() {
    let g = Grid::from_fn(5, 4, 3, 0.25, |_, _, _| [1.5, -2.0, 0.75]);
    let vort = g.field().vorticity().unwrap();
    assert_eq!(vort.len(), 60);
    for omega in vort {
        for c in omega {
            assert_close(c, 0.0, "vorticity");
        }
    }
}

#[test]
fn solid_body_rotation_has_vorticity_two_omega_inside() {
    let omega = 0.8;
    let g = Grid::from_fn(6, 6, 4, 0.5, |x, y, _| [-omega * y, omega * x, 0.0]);
    let vort = g.field().vorticity().unwrap();
    for z in 1..g.nz - 1 {
        for y in 1..g.ny - 1 {
            for x in 1..g.nx - 1 {
                let [a, b, c] = vort[g.idx(x, y, z)];
                assert_close(a, 0.0, "omega_x");
                assert_close(b, 0.0, "omega_y");
                assert_close(c, 2.0 * omega, "omega_z");
            }
        }
    }
}

#[test]
fn solid_body_rotation_is_divergence_free() {
    let omega = 1.3;
    let g = Grid::from_fn(5, 5, 3, 0.2, |x, y, _| [-omega * y, omega * x, 0.0]);
    for d in g.field().divergence().unwrap() {
        assert_close(d, 0.0, "divergence");
    }
}

#[test]
fn linear_expansion_has_divergence_three_everywhere() {
    // One-sided boundary stencils are exact for linear fields, so boundary
    // cells match the interior.
    let g = Grid::from_fn(4, 5, 6, 0.1, |x, y, z| [x, y, z]);
    for d in g.field().divergence().unwrap() {
        assert_close(d, 3.0, "divergence");
    }
}

#[test]
fn linear_expansion_is_irrotational() {
    let g = Grid::from_fn(4, 4, 4, 0.3, |x, y, z| [x, y, z]);
    for omega in g.field().vorticity().unwrap() {
        for c in omega {
            assert_close(c, 0.0, "vorticity");
        }
    }
}

#[test]
fn vorticity_components_follow_curl_definition() {
    // u = (z, x, y) -> curl = (∂w/∂y − ∂v/∂z, ∂u/∂z − ∂w/∂x, ∂v/∂x − ∂u/∂y) = (1, 1, 1).
    let g = Grid::from_fn(4, 4, 4, 0.5, |x, y, z| [z, x, y]);
    for [a, b, c] in g.field().vorticity().unwrap() {
        assert_close(a, 1.0, "omega_x");
        assert_close(b, 1.0, "omega_y");
        assert_close(c, 1.0, "omega_z");
    }
}

#[test]
fn quadratic_field_uses_central_inside_and_one_sided_at_boundary() {
    // u = x² along a 1D line with spacing 1: cell centres at 0.5, 1.5, 2.5, 3.5.
    let g = Grid::from_fn(4, 1, 1, 1.0, |x, _, _| [x * x, 0.0, 0.0]);
    let div = g.field().divergence().unwrap();
    // Central difference is exact for quadratics: 2x.
    assert_close(div[1], 3.0, "interior x=1.5");
    assert_close(div[2], 5.0, "interior x=2.5");
    // One-sided: (2.25 − 0.25)/1 and (12.25 − 6.25)/1.
    assert_close(div[0], 2.0, "left boundary");
    assert_close(div[3], 6.0, "right boundary");
}

#[test]
fn single_cell_thick_dimension_contributes_no_derivative() {
    // nz = 1: w varies in nothing measurable along z, so only x/y terms count.
    let g = Grid::from_fn(5, 4, 1, 0.25, |x, y, _| [x, 2.0 * y, 7.0]);
    for d in g.field().divergence().unwrap() {
        assert_close(d, 3.0, "divergence");
    }
    let omega = 0.5;
    let rot = Grid::from_fn(5, 5, 1, 0.25, |x, y, _| [-omega * y, omega * x, 0.0]);
    for [a, b, c] in rot.field().vorticity().unwrap() {
        assert_close(a, 0.0, "omega_x");
        assert_close(b, 0.0, "omega_y");
        assert_close(c, 2.0 * omega, "omega_z");
    }
}

#[test]
fn single_cell_field_has_zero_derivatives() {
    let g = Grid::from_fn(1, 1, 1, 1.0, |_, _, _| [3.0, 4.0, 0.0]);
    let f = g.field();
    assert_eq!(f.validate(), Ok(1));
    assert_eq!(f.divergence().unwrap(), vec![0.0]);
    assert_eq!(f.vorticity().unwrap(), vec![[0.0, 0.0, 0.0]]);
    let stats = field_stats(&f, 1.0, 0.1).unwrap();
    assert_close(stats.max_speed, 5.0, "max_speed");
}

#[test]
fn line_fields_along_each_axis_work() {
    let gx = Grid::from_fn(6, 1, 1, 0.5, |x, _, _| [x, 0.0, 0.0]);
    let gy = Grid::from_fn(1, 6, 1, 0.5, |_, y, _| [0.0, y, 0.0]);
    let gz = Grid::from_fn(1, 1, 6, 0.5, |_, _, z| [0.0, 0.0, z]);
    for g in [&gx, &gy, &gz] {
        for d in g.field().divergence().unwrap() {
            assert_close(d, 1.0, "divergence");
        }
    }
}

// ---------------------------------------------------------------- statistics

#[test]
fn kinetic_energy_is_half_rho_sum_speed_squared_cell_volume() {
    let g = Grid::from_fn(3, 2, 2, 0.5, |x, y, z| [x, -y, 2.0 * z]);
    let rho = 1.2;
    let stats = field_stats(&g.field(), rho, 0.01).unwrap();
    let sum: f64 = (0..g.u.len())
        .map(|i| g.u[i] * g.u[i] + g.v[i] * g.v[i] + g.w[i] * g.w[i])
        .sum();
    let expected = 0.5 * rho * sum * 0.5_f64.powi(3);
    assert_close(stats.kinetic_energy, expected, "kinetic_energy");
}

#[test]
fn kinetic_energy_of_uniform_flow_matches_closed_form() {
    let g = Grid::from_fn(4, 3, 2, 0.1, |_, _, _| [3.0, 0.0, 4.0]);
    let stats = field_stats(&g.field(), 2.0, 0.05).unwrap();
    // ½ · 2 · 24 cells · 25 · 0.001
    assert_close(stats.kinetic_energy, 0.6, "kinetic_energy");
    assert_close(stats.max_speed, 5.0, "max_speed");
}

#[test]
fn cfl_is_max_speed_dt_over_dx() {
    let g = Grid::from_fn(4, 4, 4, 0.25, |x, y, z| [x, y, z]);
    let dt = 0.02;
    let stats = field_stats(&g.field(), 1.0, dt).unwrap();
    let max_speed = (0..g.u.len())
        .map(|i| (g.u[i] * g.u[i] + g.v[i] * g.v[i] + g.w[i] * g.w[i]).sqrt())
        .fold(0.0_f64, f64::max);
    assert_close(stats.max_speed, max_speed, "max_speed");
    assert_close(stats.cfl, max_speed * dt / 0.25, "cfl");
}

#[test]
fn divergence_stats_for_linear_expansion() {
    let g = Grid::from_fn(3, 3, 3, 0.5, |x, y, z| [x, y, z]);
    let stats = field_stats(&g.field(), 1.0, 0.1).unwrap();
    assert_close(stats.max_abs_divergence, 3.0, "max_abs_divergence");
    assert_close(stats.rms_divergence, 3.0, "rms_divergence");
    assert_close(stats.max_vorticity, 0.0, "max_vorticity");
    assert_close(stats.enstrophy, 0.0, "enstrophy");
}

#[test]
fn vorticity_stats_for_solid_body_rotation() {
    let omega = 0.5;
    let h = 0.25;
    let g = Grid::from_fn(4, 4, 1, h, |x, y, _| [-omega * y, omega * x, 0.0]);
    let stats = field_stats(&g.field(), 1.0, 0.1).unwrap();
    assert_close(stats.max_vorticity, 2.0 * omega, "max_vorticity");
    // ½ Σ (2ω)² dx³ over 16 cells.
    let expected = 0.5 * 16.0 * (2.0 * omega).powi(2) * h.powi(3);
    assert_close(stats.enstrophy, expected, "enstrophy");
    assert_close(stats.max_abs_divergence, 0.0, "max_abs_divergence");
}

#[test]
fn rms_divergence_is_root_mean_square() {
    let g = Grid::from_fn(4, 1, 1, 1.0, |x, _, _| [x * x, 0.0, 0.0]);
    let stats = field_stats(&g.field(), 1.0, 1.0).unwrap();
    // Divergence values 2, 3, 5, 6 (see quadratic stencil test).
    let expected = ((4.0 + 9.0 + 25.0 + 36.0) / 4.0_f64).sqrt();
    assert_close(stats.rms_divergence, expected, "rms_divergence");
    assert_close(stats.max_abs_divergence, 6.0, "max_abs_divergence");
}

#[test]
fn quiescent_field_has_all_zero_stats() {
    let g = Grid::from_fn(3, 3, 3, 1.0, |_, _, _| [0.0, 0.0, 0.0]);
    let stats = field_stats(&g.field(), 1000.0, 0.01).unwrap();
    assert_eq!(
        stats,
        FieldStats {
            max_speed: 0.0,
            kinetic_energy: 0.0,
            max_abs_divergence: 0.0,
            rms_divergence: 0.0,
            max_vorticity: 0.0,
            enstrophy: 0.0,
            cfl: 0.0,
        }
    );
}

// ---------------------------------------------------------------- errors

#[test]
fn validate_returns_cell_count() {
    let g = Grid::from_fn(3, 4, 5, 1.0, |_, _, _| [0.0; 3]);
    assert_eq!(g.field().validate(), Ok(60));
}

#[test]
fn zero_dimension_is_rejected() {
    for (nx, ny, nz) in [(0, 2, 2), (2, 0, 2), (2, 2, 0)] {
        let f = CollocatedField {
            nx,
            ny,
            nz,
            spacing: 1.0,
            u: &[],
            v: &[],
            w: &[],
        };
        assert_eq!(f.validate(), Err(DiagnosticsError::ZeroDim));
        assert_eq!(f.divergence(), Err(DiagnosticsError::ZeroDim));
        assert_eq!(f.vorticity(), Err(DiagnosticsError::ZeroDim));
        assert_eq!(field_stats(&f, 1.0, 1.0), Err(DiagnosticsError::ZeroDim));
    }
}

#[test]
fn length_mismatch_reports_expected_and_got() {
    let ok = vec![0.0; 8];
    let short = vec![0.0; 7];
    let long = vec![0.0; 9];
    let base = CollocatedField {
        nx: 2,
        ny: 2,
        nz: 2,
        spacing: 1.0,
        u: &ok,
        v: &ok,
        w: &ok,
    };
    let expect = |got| DiagnosticsError::LengthMismatch { expected: 8, got };
    assert_eq!(
        CollocatedField { u: &short, ..base }.validate(),
        Err(expect(7))
    );
    assert_eq!(
        CollocatedField { v: &long, ..base }.validate(),
        Err(expect(9))
    );
    assert_eq!(
        CollocatedField { w: &short, ..base }.divergence(),
        Err(expect(7))
    );
}

#[test]
fn non_finite_values_report_component_and_index() {
    let mut g = Grid::from_fn(3, 3, 3, 1.0, |_, _, _| [1.0, 1.0, 1.0]);
    let i = g.idx(2, 1, 2);
    g.v[i] = f64::NAN;
    g.w[0] = f64::INFINITY;
    assert_eq!(
        g.field().validate(),
        Err(DiagnosticsError::NonFinite {
            component: 'v',
            index: i
        })
    );
    g.u[5] = f64::NEG_INFINITY;
    assert_eq!(
        g.field().vorticity(),
        Err(DiagnosticsError::NonFinite {
            component: 'u',
            index: 5
        })
    );
    g.u[5] = 0.0;
    g.v[i] = 0.0;
    assert_eq!(
        field_stats(&g.field(), 1.0, 1.0),
        Err(DiagnosticsError::NonFinite {
            component: 'w',
            index: 0
        })
    );
}

#[test]
fn bad_spacing_is_rejected() {
    let data = vec![0.0; 1];
    for h in [0.0, -1.0, f64::NAN, f64::INFINITY, -0.0] {
        let f = CollocatedField {
            nx: 1,
            ny: 1,
            nz: 1,
            spacing: h,
            u: &data,
            v: &data,
            w: &data,
        };
        match f.validate() {
            Err(DiagnosticsError::BadSpacing(got)) => {
                assert!(
                    got.to_bits() == h.to_bits(),
                    "spacing {h} reported as {got}"
                );
            }
            other => panic!("spacing {h}: expected BadSpacing, got {other:?}"),
        }
    }
}

#[test]
fn overflowing_dimensions_are_too_large() {
    let f = CollocatedField {
        nx: usize::MAX,
        ny: 2,
        nz: 1,
        spacing: 1.0,
        u: &[],
        v: &[],
        w: &[],
    };
    assert_eq!(f.validate(), Err(DiagnosticsError::TooLarge));
    let f = CollocatedField {
        nx: 1,
        ny: usize::MAX / 2 + 1,
        nz: 4,
        ..f
    };
    assert_eq!(f.validate(), Err(DiagnosticsError::TooLarge));
}

#[test]
fn cell_cap_is_two_to_the_twenty_six() {
    assert_eq!(MAX_CELLS, 1 << 26);
    let over = CollocatedField {
        nx: 1 << 13,
        ny: 1 << 13,
        nz: 2,
        spacing: 1.0,
        u: &[],
        v: &[],
        w: &[],
    };
    assert_eq!(over.validate(), Err(DiagnosticsError::TooLarge));
    // Exactly at the cap passes the size check and fails on length instead.
    let at_cap = CollocatedField { nz: 1, ..over };
    assert_eq!(
        at_cap.validate(),
        Err(DiagnosticsError::LengthMismatch {
            expected: MAX_CELLS,
            got: 0
        })
    );
}

#[test]
fn bad_density_is_rejected() {
    let g = Grid::from_fn(2, 2, 2, 1.0, |_, _, _| [1.0, 0.0, 0.0]);
    for rho in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        match field_stats(&g.field(), rho, 0.1) {
            Err(DiagnosticsError::BadDensity(got)) => {
                assert!(got.to_bits() == rho.to_bits());
            }
            other => panic!("density {rho}: expected BadDensity, got {other:?}"),
        }
    }
}

#[test]
fn bad_time_step_is_rejected() {
    let g = Grid::from_fn(2, 2, 2, 1.0, |_, _, _| [1.0, 0.0, 0.0]);
    for dt in [0.0, -0.5, f64::NAN, f64::NEG_INFINITY] {
        match field_stats(&g.field(), 1.0, dt) {
            Err(DiagnosticsError::BadTimeStep(got)) => {
                assert!(got.to_bits() == dt.to_bits());
            }
            other => panic!("dt {dt}: expected BadTimeStep, got {other:?}"),
        }
    }
}

#[test]
fn errors_display_meaningful_messages() {
    let cases = [
        (DiagnosticsError::ZeroDim, "zero-sized"),
        (
            DiagnosticsError::LengthMismatch {
                expected: 8,
                got: 7,
            },
            "expected 8 values, got 7",
        ),
        (DiagnosticsError::BadSpacing(-1.0), "spacing"),
        (
            DiagnosticsError::NonFinite {
                component: 'w',
                index: 3,
            },
            "component w at index 3",
        ),
        (DiagnosticsError::TooLarge, "67108864"),
        (DiagnosticsError::BadDensity(0.0), "density"),
        (DiagnosticsError::BadTimeStep(0.0), "time step"),
    ];
    for (err, needle) in cases {
        let text = err.to_string();
        assert!(text.contains(needle), "{text:?} lacks {needle:?}");
        let _: &dyn std::error::Error = &err;
    }
}
