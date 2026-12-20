use cfd::laminar_profiles::{ChannelFlow, LaminarError, PipeFlow};
use std::f64::consts::PI;

const H: f64 = 0.01;
const MU: f64 = 1.0e-3;
const G: f64 = -50.0;
const U: f64 = 0.2;

fn rel_close(a: f64, b: f64, tol: f64) -> bool {
    let scale = a.abs().max(b.abs()).max(f64::MIN_POSITIVE);
    (a - b).abs() <= tol * scale
}

fn simpson<F: Fn(f64) -> f64>(f: F, a: f64, b: f64, n: usize) -> f64 {
    assert!(n.is_multiple_of(2));
    let dx = (b - a) / n as f64;
    let mut sum = f(a) + f(b);
    for i in 1..n {
        let x = a + dx * i as f64;
        sum += if !i.is_multiple_of(2) { 4.0 } else { 2.0 } * f(x);
    }
    sum * dx / 3.0
}

fn channel(g: f64, u: f64) -> ChannelFlow {
    ChannelFlow::new(H, MU, g, u).expect("valid channel")
}

fn pipe(r: f64, mu: f64, g: f64) -> PipeFlow {
    PipeFlow::new(r, mu, g).expect("valid pipe")
}

#[test]
fn channel_no_slip_at_both_walls() {
    let flow = channel(G, U);
    assert_eq!(flow.velocity(-H).unwrap(), 0.0);
    assert!(rel_close(flow.velocity(H).unwrap(), U, 1e-14));
}

#[test]
fn pure_couette_is_linear() {
    let flow = channel(0.0, U);
    for i in 0..=20 {
        let y = -H + 2.0 * H * i as f64 / 20.0;
        let expected = U * (y + H) / (2.0 * H);
        assert!((flow.velocity(y).unwrap() - expected).abs() <= 1e-15);
    }
    // Constant slope: equal shear at both walls, equal to μU/(2h).
    let tau = MU * U / (2.0 * H);
    assert!(rel_close(flow.wall_shear_lower(), tau, 1e-14));
    assert!(rel_close(flow.wall_shear_upper(), tau, 1e-14));
    assert_eq!(flow.max_velocity_location(), None);
}

#[test]
fn pure_poiseuille_is_parabolic_and_symmetric() {
    let flow = channel(G, 0.0);
    let umax = -G * H * H / (2.0 * MU);
    for i in 0..=20 {
        let y = -H + 2.0 * H * i as f64 / 20.0;
        let u = flow.velocity(y).unwrap();
        let expected = umax * (1.0 - (y / H) * (y / H));
        assert!((u - expected).abs() <= 1e-12 * umax);
        assert_eq!(u, flow.velocity(-y).unwrap());
    }
}

#[test]
fn pure_poiseuille_max_at_centre() {
    let flow = channel(G, 0.0);
    let y = flow.max_velocity_location().expect("extremum exists");
    assert_eq!(y, 0.0);
    let umax = flow.velocity(0.0).unwrap();
    for i in 0..=100 {
        let yy = -H + 2.0 * H * i as f64 / 100.0;
        assert!(flow.velocity(yy).unwrap() <= umax);
    }
}

#[test]
fn combined_max_location_is_zero_shear_point() {
    let flow = channel(G, U);
    let y = flow.max_velocity_location().expect("inside channel");
    assert!(
        y > 0.0 && y < H,
        "moving upper wall shifts peak upward: {y}"
    );
    let eps = 1e-6 * H;
    let u0 = flow.velocity(y).unwrap();
    assert!(flow.velocity(y - eps).unwrap() <= u0);
    assert!(flow.velocity(y + eps).unwrap() <= u0);
    // A strong wall speed pushes the stationary point out of the channel.
    let strong = channel(-1.0, 10.0);
    assert_eq!(strong.max_velocity_location(), None);
}

#[test]
fn channel_flow_rate_matches_simpson() {
    for &(g, u) in &[(G, U), (G, 0.0), (0.0, U), (30.0, -0.1), (-5.0, -0.4)] {
        let flow = channel(g, u);
        let q = simpson(|y| flow.velocity(y).unwrap(), -H, H, 2000);
        assert!(
            rel_close(flow.flow_rate_per_width(), q, 1e-10),
            "g={g} u={u}: {} vs {q}",
            flow.flow_rate_per_width()
        );
    }
}

#[test]
fn channel_mean_is_flow_rate_over_gap() {
    let flow = channel(G, U);
    assert!(rel_close(
        flow.mean_velocity(),
        flow.flow_rate_per_width() / (2.0 * H),
        1e-14
    ));
}

#[test]
fn channel_superposition() {
    let combined = channel(G, U);
    let couette = channel(0.0, U);
    let poiseuille = channel(G, 0.0);
    for i in 0..=40 {
        let y = -H + 2.0 * H * i as f64 / 40.0;
        let sum = couette.velocity(y).unwrap() + poiseuille.velocity(y).unwrap();
        assert!((combined.velocity(y).unwrap() - sum).abs() <= 1e-14);
    }
    assert!(rel_close(
        combined.flow_rate_per_width(),
        couette.flow_rate_per_width() + poiseuille.flow_rate_per_width(),
        1e-14
    ));
    assert!(rel_close(
        combined.wall_shear_lower(),
        couette.wall_shear_lower() + poiseuille.wall_shear_lower(),
        1e-14
    ));
}

#[test]
fn channel_wall_shear_signs_and_values() {
    let flow = channel(G, 0.0);
    // Forward flow: velocity rises away from the lower wall, falls toward the upper.
    assert!(flow.wall_shear_lower() > 0.0);
    assert!(flow.wall_shear_upper() < 0.0);
    assert!(rel_close(flow.wall_shear_lower(), -G * H, 1e-14));
    // Wall shear equals μ du/dy from a central finite difference.
    let combined = channel(G, U);
    let d = 1e-7 * H;
    let lower_fd = MU * (combined.velocity(-H + 2.0 * d).unwrap() - combined.velocity(-H).unwrap())
        / (2.0 * d);
    assert!(rel_close(combined.wall_shear_lower(), lower_fd, 1e-5));
    let upper_fd =
        MU * (combined.velocity(H).unwrap() - combined.velocity(H - 2.0 * d).unwrap()) / (2.0 * d);
    assert!(rel_close(combined.wall_shear_upper(), upper_fd, 1e-5));
    // Momentum balance: net wall traction balances the pressure force per width.
    let net = combined.wall_shear_upper() - combined.wall_shear_lower();
    assert!(rel_close(net, 2.0 * H * G, 1e-12));
}

#[test]
fn reversed_gradient_flips_sign() {
    let fwd = channel(G, 0.0);
    let rev = channel(-G, 0.0);
    for i in 0..=10 {
        let y = -H + 2.0 * H * i as f64 / 10.0;
        assert_eq!(rev.velocity(y).unwrap(), -fwd.velocity(y).unwrap());
    }
    assert_eq!(rev.flow_rate_per_width(), -fwd.flow_rate_per_width());
    assert_eq!(rev.wall_shear_lower(), -fwd.wall_shear_lower());
    assert_eq!(rev.max_velocity_location(), Some(0.0));
    let pf = pipe(0.02, MU, G);
    let pr = pipe(0.02, MU, -G);
    assert_eq!(pr.flow_rate(), -pf.flow_rate());
    assert_eq!(pr.velocity(0.005).unwrap(), -pf.velocity(0.005).unwrap());
    assert_eq!(pr.wall_shear(), -pf.wall_shear());
}

#[test]
fn channel_domain_tolerance_and_outside() {
    let flow = channel(G, U);
    let edge = H * (1.0 + 5e-13);
    assert_eq!(flow.velocity(-edge).unwrap(), 0.0);
    assert!(rel_close(flow.velocity(edge).unwrap(), U, 1e-14));
    for &y in &[H * 1.001, -H * 1.001, H * (1.0 + 1e-10)] {
        assert_eq!(
            flow.velocity(y),
            Err(LaminarError::OutsideDomain { coord: y })
        );
    }
}

#[test]
fn pipe_centreline_is_twice_mean() {
    let flow = pipe(0.02, MU, G);
    let centre = flow.velocity(0.0).unwrap();
    assert_eq!(centre, flow.centreline_velocity());
    assert!(rel_close(centre, 2.0 * flow.mean_velocity(), 1e-14));
    assert!(rel_close(centre, -G * 0.02 * 0.02 / (4.0 * MU), 1e-14));
}

#[test]
fn pipe_flow_rate_matches_simpson() {
    for &(r, g) in &[(0.02, G), (1.5, 3.0), (1e-4, -1e4)] {
        let flow = pipe(r, MU, g);
        let q = simpson(|x| 2.0 * PI * x * flow.velocity(x).unwrap(), 0.0, r, 2000);
        assert!(rel_close(flow.flow_rate(), q, 1e-10), "r={r}");
        assert!(rel_close(
            flow.flow_rate(),
            -PI * r.powi(4) * g / (8.0 * MU),
            1e-14
        ));
        assert!(rel_close(
            flow.mean_velocity(),
            flow.flow_rate() / (PI * r * r),
            1e-14
        ));
    }
}

#[test]
fn pipe_wall_no_slip_and_shear() {
    let r = 0.02;
    let flow = pipe(r, MU, G);
    assert_eq!(flow.velocity(r).unwrap(), 0.0);
    assert!(rel_close(flow.wall_shear(), G * r / 2.0, 1e-14));
    let d = 1e-7 * r;
    let fd = MU * (flow.velocity(r).unwrap() - flow.velocity(r - 2.0 * d).unwrap()) / (2.0 * d);
    assert!(rel_close(flow.wall_shear(), fd, 1e-5));
}

#[test]
fn pipe_friction_times_reynolds_is_64() {
    for &(r, mu, g, rho) in &[
        (0.02, MU, G, 1000.0),
        (0.5, 0.1, 2.0, 1.2),
        (1e-3, 1.8e-5, -0.3, 1.2),
    ] {
        let flow = pipe(r, mu, g);
        let re = flow.reynolds(rho).unwrap();
        let f = flow.darcy_friction(rho).unwrap();
        assert!(re > 0.0);
        assert!(rel_close(f * re, 64.0, 1e-12), "f*Re = {}", f * re);
        assert!(rel_close(f, 64.0 / re, 1e-12));
    }
}

#[test]
fn pipe_reynolds_value() {
    let flow = pipe(0.02, MU, G);
    let expected = 1000.0 * flow.mean_velocity() * 0.04 / MU;
    assert!(rel_close(flow.reynolds(1000.0).unwrap(), expected, 1e-14));
}

#[test]
fn pipe_outside_domain() {
    let flow = pipe(0.02, MU, G);
    for &r in &[-1e-9, -0.01, 0.0200001, 1.0] {
        assert_eq!(
            flow.velocity(r),
            Err(LaminarError::OutsideDomain { coord: r })
        );
    }
    assert!(flow.velocity(0.0).is_ok());
}

#[test]
fn rejects_non_finite_inputs() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            ChannelFlow::new(bad, MU, G, U),
            Err(LaminarError::NonFinite("half_height"))
        ));
        assert!(matches!(
            ChannelFlow::new(H, bad, G, U),
            Err(LaminarError::NonFinite("viscosity"))
        ));
        assert!(matches!(
            ChannelFlow::new(H, MU, bad, U),
            Err(LaminarError::NonFinite("dpdx"))
        ));
        assert!(matches!(
            ChannelFlow::new(H, MU, G, bad),
            Err(LaminarError::NonFinite("wall_speed"))
        ));
        assert!(matches!(
            PipeFlow::new(bad, MU, G),
            Err(LaminarError::NonFinite("radius"))
        ));
        assert!(matches!(
            PipeFlow::new(0.02, bad, G),
            Err(LaminarError::NonFinite("viscosity"))
        ));
        assert!(matches!(
            PipeFlow::new(0.02, MU, bad),
            Err(LaminarError::NonFinite("dpdx"))
        ));
        assert_eq!(
            channel(G, U).velocity(bad),
            Err(LaminarError::NonFinite("y"))
        );
        assert_eq!(
            pipe(0.02, MU, G).velocity(bad),
            Err(LaminarError::NonFinite("r"))
        );
        assert_eq!(
            pipe(0.02, MU, G).reynolds(bad),
            Err(LaminarError::NonFinite("density"))
        );
        assert_eq!(
            pipe(0.02, MU, G).darcy_friction(bad),
            Err(LaminarError::NonFinite("density"))
        );
    }
}

#[test]
fn rejects_zero_and_negative_parameters() {
    for bad in [0.0, -0.0, -1.0] {
        assert_eq!(
            ChannelFlow::new(bad, MU, G, U),
            Err(LaminarError::NonPositive("half_height"))
        );
        assert_eq!(
            ChannelFlow::new(H, bad, G, U),
            Err(LaminarError::NonPositive("viscosity"))
        );
        assert_eq!(
            PipeFlow::new(bad, MU, G),
            Err(LaminarError::NonPositive("radius"))
        );
        assert_eq!(
            PipeFlow::new(0.02, bad, G),
            Err(LaminarError::NonPositive("viscosity"))
        );
        assert_eq!(
            pipe(0.02, MU, G).reynolds(bad),
            Err(LaminarError::NonPositive("density"))
        );
        assert_eq!(
            pipe(0.02, MU, G).darcy_friction(bad),
            Err(LaminarError::NonPositive("density"))
        );
    }
}

#[test]
fn rejects_overflowing_derived_quantities() {
    assert!(matches!(
        ChannelFlow::new(1e200, 1e-200, 1e100, 0.0),
        Err(LaminarError::NonFinite(_))
    ));
    assert!(matches!(
        PipeFlow::new(1e100, 1e-10, -1e10),
        Err(LaminarError::NonFinite(_))
    ));
    assert!(matches!(
        pipe(1e50, 1.0, -1.0).reynolds(1e300),
        Err(LaminarError::NonFinite("reynolds"))
    ));
}

#[test]
fn zero_gradient_and_wall_speed_give_zero_field() {
    let flow = channel(0.0, 0.0);
    for i in 0..=10 {
        let y = -H + 2.0 * H * i as f64 / 10.0;
        assert_eq!(flow.velocity(y).unwrap(), 0.0);
    }
    assert_eq!(flow.flow_rate_per_width(), 0.0);
    assert_eq!(flow.mean_velocity(), 0.0);
    assert_eq!(flow.wall_shear_lower(), 0.0);
    assert_eq!(flow.wall_shear_upper(), 0.0);
    assert_eq!(flow.max_velocity_location(), None);

    let still = pipe(0.02, MU, 0.0);
    assert_eq!(still.velocity(0.01).unwrap(), 0.0);
    assert_eq!(still.flow_rate(), 0.0);
    assert_eq!(still.wall_shear(), 0.0);
    assert_eq!(still.reynolds(1000.0).unwrap(), 0.0);
    // Friction factor is undefined without flow: fail closed, no panic.
    assert_eq!(
        still.darcy_friction(1000.0),
        Err(LaminarError::NonPositive("mean speed"))
    );
}

#[test]
fn pipe_flow_rate_scales_with_radius_to_fourth() {
    let base = pipe(0.01, MU, G).flow_rate();
    for k in [2.0_f64, 3.0, 10.0] {
        let scaled = pipe(0.01 * k, MU, G).flow_rate();
        assert!(rel_close(scaled / base, k.powi(4), 1e-12), "k={k}");
    }
}

#[test]
fn flow_rate_inversely_proportional_to_viscosity() {
    let p1 = pipe(0.02, MU, G).flow_rate();
    let p2 = pipe(0.02, 4.0 * MU, G).flow_rate();
    assert!(rel_close(p1 / p2, 4.0, 1e-14));
    let c1 = channel(G, 0.0).flow_rate_per_width();
    let c2 = ChannelFlow::new(H, 4.0 * MU, G, 0.0)
        .unwrap()
        .flow_rate_per_width();
    assert!(rel_close(c1 / c2, 4.0, 1e-14));
}

#[test]
fn channel_flow_rate_scales_with_half_height_cubed() {
    let base = channel(G, 0.0).flow_rate_per_width();
    let doubled = ChannelFlow::new(2.0 * H, MU, G, 0.0)
        .unwrap()
        .flow_rate_per_width();
    assert!(rel_close(doubled / base, 8.0, 1e-14));
}

#[test]
fn accessors_round_trip() {
    let c = channel(G, U);
    assert_eq!(
        (c.half_height(), c.viscosity(), c.dpdx(), c.wall_speed()),
        (H, MU, G, U)
    );
    let p = pipe(0.02, MU, G);
    assert_eq!((p.radius(), p.viscosity(), p.dpdx()), (0.02, MU, G));
}

#[test]
fn error_display_is_descriptive() {
    assert!(LaminarError::NonFinite("dpdx").to_string().contains("dpdx"));
    assert!(
        LaminarError::NonPositive("radius")
            .to_string()
            .contains("radius")
    );
    assert!(
        LaminarError::OutsideDomain { coord: 2.5 }
            .to_string()
            .contains("2.5")
    );
}

#[test]
fn deterministic_bitwise() {
    let run = || {
        let c = channel(G, U);
        let p = pipe(0.02, MU, G);
        let mut out = Vec::new();
        for i in 0..=50 {
            let y = -H + 2.0 * H * i as f64 / 50.0;
            out.push(c.velocity(y).unwrap().to_bits());
            out.push(p.velocity(0.02 * i as f64 / 50.0).unwrap().to_bits());
        }
        out.push(c.flow_rate_per_width().to_bits());
        out.push(c.max_velocity_location().unwrap().to_bits());
        out.push(p.flow_rate().to_bits());
        out.push(p.darcy_friction(1000.0).unwrap().to_bits());
        out
    };
    assert_eq!(run(), run());
}

// HR-G2704 regressions: extreme but valid scales must not overflow internally.

#[test]
fn channel_huge_half_height_poiseuille_stays_finite() {
    // (h - y)(h + y) would overflow for h = 1e160.
    let flow = ChannelFlow::new(1e160, 1.0, 0.0, 0.0).unwrap();
    assert_eq!(flow.velocity(0.0).unwrap(), 0.0);

    let flow = ChannelFlow::new(1e160, 1.0, -1e-320, 0.0).unwrap();
    let expected = 0.5 * 1e-320 * 1e160 * 1e160;
    let u = flow.velocity(0.0).unwrap();
    assert!(u.is_finite());
    // dpdx is subnormal (~11 significant bits), so compare loosely.
    assert!(rel_close(u, expected, 1e-3), "{u} vs {expected}");
    assert_eq!(flow.velocity(1e160).unwrap(), 0.0);
    assert_eq!(flow.velocity(-1e160).unwrap(), 0.0);
}

#[test]
fn channel_huge_wall_speed_couette_stays_finite() {
    let flow = ChannelFlow::new(1.0, 1.0, 0.0, 1e308).unwrap();
    assert_eq!(flow.velocity(1.0).unwrap(), 1e308);
    assert_eq!(flow.velocity(-1.0).unwrap(), 0.0);
    assert!(rel_close(flow.velocity(0.0).unwrap(), 5e307, 1e-15));
}

#[test]
fn channel_huge_half_height_domain_check() {
    let flow = ChannelFlow::new(1e308, 1.0, 0.0, 0.0).unwrap();
    assert_eq!(flow.velocity(1e308).unwrap(), 0.0);
    assert_eq!(flow.velocity(-1e308).unwrap(), 0.0);
    assert_eq!(
        flow.velocity(f64::MAX),
        Err(LaminarError::OutsideDomain { coord: f64::MAX })
    );
    assert_eq!(
        flow.velocity(-f64::MAX),
        Err(LaminarError::OutsideDomain { coord: -f64::MAX })
    );

    // Q = U h stays finite for U = 1; U = 2 genuinely overflows Q.
    let moving = ChannelFlow::new(1e308, 1.0, 0.0, 1.0).unwrap();
    assert_eq!(moving.velocity(1e308).unwrap(), 1.0);
    assert_eq!(moving.velocity(0.0).unwrap(), 0.5);
    assert_eq!(
        ChannelFlow::new(1e308, 1.0, 0.0, 2.0),
        Err(LaminarError::NonFinite("flow_rate_per_width"))
    );
}

#[test]
fn pipe_huge_viscosity_keeps_nonzero_flow() {
    // 8μ would overflow for μ = 1e308 and silently zero the flow.
    let flow = PipeFlow::new(1.0, 1e308, -1e307).unwrap();
    assert_eq!(flow.wall_shear(), -5e306);
    assert!(rel_close(flow.mean_velocity(), 0.0125, 1e-14));
    assert!(rel_close(flow.centreline_velocity(), 0.025, 1e-14));
    assert!(rel_close(flow.velocity(0.0).unwrap(), 0.025, 1e-14));
    assert!(rel_close(flow.flow_rate(), PI * 0.0125, 1e-14));
    // At rho = 1, Re = 2.5e-310 and f = 64 / Re genuinely overflows.
    assert_eq!(
        flow.darcy_friction(1.0),
        Err(LaminarError::NonFinite("darcy_friction"))
    );
    let rho = 1e10;
    let f = flow.darcy_friction(rho).unwrap();
    let re = flow.reynolds(rho).unwrap();
    assert!(rel_close(re, 2.5e-300, 1e-14), "Re = {re}");
    assert!(rel_close(f * re, 64.0, 1e-12), "f*Re = {}", f * re);
}

#[test]
fn channel_huge_viscosity_keeps_nonzero_flow() {
    let flow = ChannelFlow::new(1.0, 1e308, -1e307, 0.0).unwrap();
    assert!(rel_close(flow.velocity(0.0).unwrap(), 0.05, 1e-14));
    assert!(rel_close(flow.mean_velocity(), 0.1 / 3.0, 1e-14));
    assert!(rel_close(flow.flow_rate_per_width(), 0.2 / 3.0, 1e-14));
    assert_eq!(flow.wall_shear_lower(), 1e307);
    assert_eq!(flow.wall_shear_upper(), -1e307);
    assert_eq!(flow.max_velocity_location(), Some(0.0));
}

#[test]
fn pipe_huge_radius_velocity_stays_finite() {
    // R² overflows, but every reported quantity is in range.
    let flow = PipeFlow::new(1e160, 1e20, -1e-320).unwrap();
    let u = flow.velocity(0.0).unwrap();
    let expected = 1e-320 * 1e160 / 4e20 * 1e160; // ≈ 2.5e-21
    assert!(rel_close(u, expected, 1e-3), "{u} vs {expected}");
    assert_eq!(u, flow.centreline_velocity());
    assert!(rel_close(flow.velocity(0.5e160).unwrap(), 0.75 * u, 1e-14));
    assert_eq!(flow.velocity(1e160).unwrap(), 0.0);
}
