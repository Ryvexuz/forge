//! Tests for `multiphysics::thermal_network` (G2302).

use multiphysics::thermal_network::{Link, NetError, Node, Scheme, ThermalNetwork, Transient};

/// Single RC: node 0 (capacitance `c`) linked with `g` to node 1 fixed at 0 K.
fn single_rc(c: f64, g: f64) -> ThermalNetwork {
    let mut net = ThermalNetwork::new();
    net.add_node(Node::free(c, 0.0)).unwrap();
    net.add_node(Node::fixed(0.0)).unwrap();
    net.add_link(Link::new(0, 1, g)).unwrap();
    net
}

/// RC response at `t_end` with step count `n`.
fn rc_value(scheme: Scheme, n: u64, t_end: f64) -> f64 {
    let net = single_rc(2.0, 3.0);
    let mut tr = Transient::new(&net, scheme, t_end / n as f64).unwrap();
    tr.set_temperatures(&[1.0, 0.0]).unwrap();
    tr.run(n, |_, _, _| {})[0]
}

fn rc_error(scheme: Scheme, n: u64) -> f64 {
    let t_end = 1.0;
    let exact = (-1.5_f64 * t_end).exp();
    (rc_value(scheme, n, t_end) - exact).abs()
}

/// Deterministic pseudo-random generator for mesh-like test networks.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
    }
}

/// A connected network of `n` nodes: a chain plus random chords, two fixed
/// nodes, random capacitances and sources (some algebraic nodes when
/// `with_algebraic`).
fn random_network(n: usize, seed: u64, with_algebraic: bool) -> ThermalNetwork {
    let mut rng = Lcg(seed);
    let mut net = ThermalNetwork::new();
    for i in 0..n {
        let node = if i == 0 {
            Node::fixed(300.0)
        } else if i == n / 2 {
            Node::fixed(350.0)
        } else {
            let c = if with_algebraic && i % 4 == 3 {
                0.0
            } else {
                1.0 + 10.0 * rng.next()
            };
            Node::free(c, 20.0 * rng.next() - 5.0)
        };
        net.add_node(node).unwrap();
    }
    for i in 1..n {
        net.add_link(Link::new(i - 1, i, 0.5 + 2.0 * rng.next()))
            .unwrap();
    }
    for _ in 0..n {
        let a = (rng.next() * n as f64) as usize % n;
        let b = (rng.next() * n as f64) as usize % n;
        if a != b {
            net.add_link(Link::new(a, b, 0.1 + rng.next())).unwrap();
        }
    }
    net
}

fn max_q(net: &ThermalNetwork) -> f64 {
    net.nodes
        .iter()
        .filter(|n| n.fixed_temp.is_none())
        .fold(0.0_f64, |a, n| a.max(n.heat_source_w.abs()))
}

fn energy_scale(tr: &Transient) -> f64 {
    [
        1.0,
        tr.stored_energy().abs(),
        tr.source_energy().abs(),
        tr.boundary_energy().abs(),
    ]
    .into_iter()
    .fold(0.0, f64::max)
}

// ---------------------------------------------------------------- analytic RC

#[test]
fn backward_euler_matches_its_discrete_recurrence() {
    let (c, g, dt) = (2.0, 3.0, 0.1);
    let net = single_rc(c, g);
    let mut tr = Transient::new(&net, Scheme::BackwardEuler, dt).unwrap();
    tr.set_temperatures(&[5.0, 0.0]).unwrap();
    let mut expected = 5.0;
    for _ in 0..20 {
        expected /= 1.0 + g * dt / c;
        let t = tr.step()[0];
        assert!((t - expected).abs() < 1e-13, "{t} vs {expected}");
    }
}

#[test]
fn crank_nicolson_matches_its_discrete_recurrence() {
    let (c, g, dt) = (2.0, 3.0, 0.1);
    let net = single_rc(c, g);
    let mut tr = Transient::new(&net, Scheme::CrankNicolson, dt).unwrap();
    tr.set_temperatures(&[5.0, 0.0]).unwrap();
    let a = g * dt / c;
    let amp = (1.0 - a / 2.0) / (1.0 + a / 2.0);
    let mut expected = 5.0;
    for _ in 0..20 {
        expected *= amp;
        let t = tr.step()[0];
        assert!((t - expected).abs() < 1e-13, "{t} vs {expected}");
    }
}

#[test]
fn single_rc_approaches_analytic_exponential() {
    let exact = (-1.5_f64).exp();
    assert!((rc_value(Scheme::BackwardEuler, 4000, 1.0) - exact).abs() < 1e-4);
    assert!((rc_value(Scheme::CrankNicolson, 400, 1.0) - exact).abs() < 1e-6);
}

#[test]
fn backward_euler_is_first_order() {
    let e1 = rc_error(Scheme::BackwardEuler, 100);
    let e2 = rc_error(Scheme::BackwardEuler, 200);
    let e3 = rc_error(Scheme::BackwardEuler, 400);
    for (a, b) in [(e1, e2), (e2, e3)] {
        let order = (a / b).log2();
        assert!((0.95..1.05).contains(&order), "BE order {order}");
    }
}

#[test]
fn crank_nicolson_is_second_order() {
    let e1 = rc_error(Scheme::CrankNicolson, 25);
    let e2 = rc_error(Scheme::CrankNicolson, 50);
    let e3 = rc_error(Scheme::CrankNicolson, 100);
    for (a, b) in [(e1, e2), (e2, e3)] {
        let order = (a / b).log2();
        assert!((1.95..2.05).contains(&order), "CN order {order}");
    }
    assert!(e3 < rc_error(Scheme::BackwardEuler, 100) / 100.0);
}

// ------------------------------------------------------------- steady state

#[test]
fn series_conductances_combine_reciprocally() {
    let gs = [2.0, 5.0, 0.5, 8.0];
    let mut net = ThermalNetwork::new();
    net.add_node(Node::fixed(400.0)).unwrap();
    for _ in 0..gs.len() - 1 {
        net.add_node(Node::free(1.0, 0.0)).unwrap();
    }
    net.add_node(Node::fixed(300.0)).unwrap();
    for (i, &g) in gs.iter().enumerate() {
        net.add_link(Link::new(i, i + 1, g)).unwrap();
    }
    let t = net.steady_state().unwrap();
    let g_eq = 1.0 / gs.iter().map(|g| 1.0 / g).sum::<f64>();
    let q_eq = g_eq * 100.0;
    for i in 0..gs.len() {
        let q = net.heat_flow(i, &t).unwrap();
        assert!((q - q_eq).abs() < 1e-10 * q_eq, "link {i}: {q} vs {q_eq}");
    }
    // Interior temperatures drop by q / g across each link.
    let mut expect = 400.0;
    for (i, &g) in gs.iter().enumerate() {
        assert!((t[i] - expect).abs() < 1e-10);
        expect -= q_eq / g;
    }
}

#[test]
fn parallel_conductances_add() {
    let gs = [1.5, 2.5, 4.0];
    let mut net = ThermalNetwork::new();
    net.add_node(Node::free(1.0, 70.0)).unwrap();
    net.add_node(Node::fixed(20.0)).unwrap();
    for &g in &gs {
        net.add_link(Link::new(0, 1, g)).unwrap();
    }
    let t = net.steady_state().unwrap();
    let g_eq: f64 = gs.iter().sum();
    assert!((t[0] - (20.0 + 70.0 / g_eq)).abs() < 1e-12);
    let total: f64 = (0..gs.len()).map(|i| net.heat_flow(i, &t).unwrap()).sum();
    assert!((total - 70.0).abs() < 1e-12);
}

#[test]
fn steady_state_residual_is_tiny_on_random_networks() {
    for seed in 1..6 {
        let net = random_network(40, seed, false);
        let t = net.steady_state().unwrap();
        let res = net.steady_state_residual(&t).unwrap();
        assert!(res < 1e-9 * max_q(&net), "seed {seed}: residual {res}");
        assert_eq!(t[0], 300.0);
        assert_eq!(t[20], 350.0);
    }
}

#[test]
fn fixed_node_reactions_balance_total_source() {
    let net = random_network(30, 7, false);
    let t = net.steady_state().unwrap();
    let net_in = net.net_heat_into(&t).unwrap();
    let total_q: f64 = net
        .nodes
        .iter()
        .filter(|n| n.fixed_temp.is_none())
        .map(|n| n.heat_source_w)
        .sum();
    let reactions: f64 = net
        .nodes
        .iter()
        .zip(&net_in)
        .filter(|(n, _)| n.fixed_temp.is_some())
        .map(|(_, q)| q)
        .sum();
    assert!((reactions - total_q).abs() < 1e-9 * max_q(&net) * 30.0);
}

#[test]
fn solution_is_invariant_under_node_relabeling() {
    let net = random_network(25, 11, false);
    let n = net.nodes.len();
    // perm[old] = new: reverse order with a rotation.
    let perm: Vec<usize> = (0..n).map(|i| (n - 1 - i + 7) % n).collect();
    let mut relabeled = ThermalNetwork::new();
    let mut new_nodes = vec![net.nodes[0]; n];
    for (old, &new) in perm.iter().enumerate() {
        new_nodes[new] = net.nodes[old];
    }
    for node in new_nodes {
        relabeled.add_node(node).unwrap();
    }
    for l in net.links.iter().rev() {
        relabeled
            .add_link(Link::new(perm[l.b], perm[l.a], l.conductance_w_per_k))
            .unwrap();
    }
    let t = net.steady_state().unwrap();
    let tr = relabeled.steady_state().unwrap();
    for (old, &new) in perm.iter().enumerate() {
        assert!((t[old] - tr[new]).abs() < 1e-10, "node {old}");
    }

    let mut a = Transient::new(&net, Scheme::CrankNicolson, 0.05).unwrap();
    let mut b = Transient::new(&relabeled, Scheme::CrankNicolson, 0.05).unwrap();
    a.run(50, |_, _, _| {});
    b.run(50, |_, _, _| {});
    for (old, &new) in perm.iter().enumerate() {
        let (x, y) = (a.temperatures()[old], b.temperatures()[new]);
        assert!((x - y).abs() < 1e-9 * (1.0 + x.abs()), "node {old}");
    }
}

#[test]
fn all_fixed_network_returns_fixed_values() {
    let mut net = ThermalNetwork::new();
    net.add_node(Node::fixed(10.0)).unwrap();
    net.add_node(Node::fixed(30.0)).unwrap();
    net.add_link(Link::new(0, 1, 2.0)).unwrap();
    let t = net.steady_state().unwrap();
    assert_eq!(t, vec![10.0, 30.0]);
    assert_eq!(net.heat_flow(0, &t).unwrap(), -40.0);
}

// ------------------------------------------------------------- validation

#[test]
fn floating_network_is_rejected_in_steady_state() {
    let mut net = ThermalNetwork::new();
    net.add_node(Node::free(1.0, 1.0)).unwrap();
    net.add_node(Node::free(1.0, -1.0)).unwrap();
    net.add_link(Link::new(0, 1, 1.0)).unwrap();
    assert_eq!(
        net.steady_state(),
        Err(NetError::FloatingSubnetwork { node: 0 })
    );
}

#[test]
fn floating_subnetwork_is_reported_by_lowest_node() {
    let mut net = ThermalNetwork::new();
    net.add_node(Node::fixed(0.0)).unwrap(); // 0
    net.add_node(Node::free(1.0, 1.0)).unwrap(); // 1, grounded
    net.add_node(Node::free(1.0, 0.0)).unwrap(); // 2, floating
    net.add_node(Node::free(1.0, 0.0)).unwrap(); // 3, floating
    net.add_link(Link::new(0, 1, 1.0)).unwrap();
    net.add_link(Link::new(3, 2, 1.0)).unwrap();
    assert_eq!(
        net.steady_state(),
        Err(NetError::FloatingSubnetwork { node: 2 })
    );
}

#[test]
fn zero_conductance_link_does_not_ground_a_node() {
    let mut net = ThermalNetwork::new();
    net.add_node(Node::fixed(0.0)).unwrap();
    net.add_node(Node::free(1.0, 1.0)).unwrap();
    net.add_link(Link::new(0, 1, 0.0)).unwrap();
    assert_eq!(
        net.steady_state(),
        Err(NetError::FloatingSubnetwork { node: 1 })
    );
}

#[test]
fn invalid_capacitance_is_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1e-3] {
        let mut net = ThermalNetwork::new();
        match net.add_node(Node::free(bad, 0.0)) {
            Err(NetError::InvalidCapacitance { node: 0, .. }) => {}
            other => panic!("{bad}: {other:?}"),
        }
        // Bypassing add_node through the public field is caught on solve.
        net.nodes.push(Node::free(bad, 0.0));
        net.nodes.push(Node::fixed(0.0));
        assert!(matches!(
            net.steady_state(),
            Err(NetError::InvalidCapacitance { node: 0, .. })
        ));
        assert!(matches!(
            Transient::new(&net, Scheme::BackwardEuler, 1.0),
            Err(NetError::InvalidCapacitance { node: 0, .. })
        ));
    }
}

#[test]
fn invalid_conductance_is_rejected() {
    for bad in [f64::NAN, f64::INFINITY, -2.0] {
        let mut net = single_rc(1.0, 1.0);
        assert!(matches!(
            net.add_link(Link::new(0, 1, bad)),
            Err(NetError::InvalidConductance { link: 1, .. })
        ));
        net.links[0].conductance_w_per_k = bad;
        assert!(matches!(
            net.steady_state(),
            Err(NetError::InvalidConductance { link: 0, .. })
        ));
        assert!(matches!(
            Transient::new(&net, Scheme::CrankNicolson, 1.0),
            Err(NetError::InvalidConductance { link: 0, .. })
        ));
    }
}

#[test]
fn invalid_heat_source_and_fixed_temperature_are_rejected() {
    let mut net = ThermalNetwork::new();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            net.add_node(Node::free(1.0, bad)),
            Err(NetError::InvalidHeatSource { node: 0, .. })
        ));
        assert!(matches!(
            net.add_node(Node::fixed(bad)),
            Err(NetError::InvalidFixedTemperature { node: 0, .. })
        ));
    }
    assert!(net.nodes.is_empty());
}

#[test]
fn self_links_and_out_of_range_nodes_are_rejected() {
    let mut net = single_rc(1.0, 1.0);
    assert_eq!(
        net.add_link(Link::new(1, 1, 1.0)),
        Err(NetError::SelfLink { link: 1, node: 1 })
    );
    assert_eq!(
        net.add_link(Link::new(0, 2, 1.0)),
        Err(NetError::NodeOutOfRange {
            link: 1,
            node: 2,
            node_count: 2
        })
    );
    net.links.push(Link::new(5, 0, 1.0));
    assert_eq!(
        net.steady_state(),
        Err(NetError::NodeOutOfRange {
            link: 1,
            node: 5,
            node_count: 2
        })
    );
    net.links[1] = Link::new(0, 0, 1.0);
    assert_eq!(
        Transient::new(&net, Scheme::BackwardEuler, 1.0).err(),
        Some(NetError::SelfLink { link: 1, node: 0 })
    );
}

#[test]
fn empty_network_is_rejected() {
    let net = ThermalNetwork::new();
    assert_eq!(net.steady_state(), Err(NetError::EmptyNetwork));
    assert_eq!(
        Transient::new(&net, Scheme::BackwardEuler, 1.0).err(),
        Some(NetError::EmptyNetwork)
    );
}

#[test]
fn invalid_time_step_is_rejected() {
    let net = single_rc(1.0, 1.0);
    for dt in [0.0, -0.1, f64::NAN, f64::INFINITY] {
        match Transient::new(&net, Scheme::CrankNicolson, dt) {
            Err(NetError::InvalidTimeStep { .. }) => {}
            other => panic!("dt {dt}: {other:?}"),
        }
    }
}

#[test]
fn bad_queries_fail_closed() {
    let net = single_rc(1.0, 1.0);
    assert_eq!(
        net.heat_flow(3, &[1.0, 0.0]),
        Err(NetError::LinkOutOfRange {
            link: 3,
            link_count: 1
        })
    );
    assert_eq!(
        net.heat_flow(0, &[1.0]),
        Err(NetError::TemperatureLengthMismatch {
            expected: 2,
            got: 1
        })
    );
    assert!(matches!(
        net.net_heat_into(&[f64::NAN, 0.0]),
        Err(NetError::InvalidTemperature { node: 0, .. })
    ));
    let mut tr = Transient::new(&net, Scheme::BackwardEuler, 0.1).unwrap();
    tr.set_temperatures(&[4.0, 0.0]).unwrap();
    assert!(matches!(
        tr.set_temperatures(&[f64::INFINITY, 0.0]),
        Err(NetError::InvalidTemperature { node: 0, .. })
    ));
    assert_eq!(tr.temperatures(), &[4.0, 0.0]);
    assert_eq!(
        tr.heat_flow(1),
        Err(NetError::LinkOutOfRange {
            link: 1,
            link_count: 1
        })
    );
    assert_eq!(tr.heat_flow(0), Ok(4.0));
}

#[test]
fn overflowing_system_is_rejected() {
    let net = single_rc(f64::MAX, 1.0);
    assert_eq!(
        Transient::new(&net, Scheme::BackwardEuler, 1e-300).err(),
        Some(NetError::NonFiniteSystem)
    );
}

// ------------------------------------------------------- transient energy

#[test]
fn energy_balance_is_exact_for_both_schemes() {
    for scheme in [Scheme::BackwardEuler, Scheme::CrankNicolson] {
        let net = random_network(30, 3, false);
        let mut tr = Transient::new(&net, scheme, 0.07).unwrap();
        let init: Vec<f64> = (0..30).map(|i| 280.0 + i as f64).collect();
        tr.set_temperatures(&init).unwrap();
        tr.run(500, |_, _, _| {});
        let res = tr.energy_balance_residual();
        assert!(
            res.abs() <= 1e-10 * energy_scale(&tr),
            "{scheme:?}: residual {res}, scale {}",
            energy_scale(&tr)
        );
        assert!(tr.boundary_energy().abs() > 1.0);
    }
}

#[test]
fn energy_balance_is_exact_with_algebraic_nodes() {
    for scheme in [Scheme::BackwardEuler, Scheme::CrankNicolson] {
        let net = random_network(32, 5, true);
        assert!(
            net.nodes
                .iter()
                .any(|n| n.capacitance_j_per_k == 0.0 && n.fixed_temp.is_none())
        );
        let mut tr = Transient::new(&net, scheme, 0.03).unwrap();
        tr.run(400, |_, _, _| {});
        let res = tr.energy_balance_residual();
        assert!(res.abs() <= 1e-10 * energy_scale(&tr), "{scheme:?}: {res}");
    }
}

#[test]
fn isolated_network_conserves_energy_and_equilibrates() {
    // Floating networks are valid in transient mode.
    let mut net = ThermalNetwork::new();
    net.add_node(Node::free(1.0, 0.0)).unwrap();
    net.add_node(Node::free(3.0, 0.0)).unwrap();
    net.add_node(Node::free(0.0, 0.0)).unwrap();
    net.add_link(Link::new(0, 2, 2.0)).unwrap();
    net.add_link(Link::new(2, 1, 2.0)).unwrap();
    let mut tr = Transient::new(&net, Scheme::BackwardEuler, 0.1).unwrap();
    tr.set_temperatures(&[400.0, 300.0, 0.0]).unwrap();
    // Algebraic node starts balanced between its neighbours.
    assert!((tr.temperatures()[2] - 350.0).abs() < 1e-12);
    let e0 = tr.stored_energy();
    tr.run(2000, |_, _, _| {});
    assert!((tr.stored_energy() - e0).abs() < 1e-10 * e0);
    let t_eq = e0 / 4.0;
    for &t in tr.temperatures() {
        assert!((t - t_eq).abs() < 1e-8, "{t} vs {t_eq}");
    }
}

#[test]
fn constant_source_in_isolated_node_heats_linearly() {
    let mut net = ThermalNetwork::new();
    net.add_node(Node::free(4.0, 2.0)).unwrap();
    let mut tr = Transient::new(&net, Scheme::CrankNicolson, 0.25).unwrap();
    tr.run(8, |_, _, _| {});
    assert!((tr.temperatures()[0] - 2.0 * 2.0 / 4.0).abs() < 1e-14);
    assert!((tr.source_energy() - 4.0).abs() < 1e-14);
}

#[test]
fn algebraic_only_subnetwork_is_rejected_in_transient() {
    let mut net = ThermalNetwork::new();
    net.add_node(Node::fixed(0.0)).unwrap();
    net.add_node(Node::free(1.0, 0.0)).unwrap();
    net.add_node(Node::free(0.0, 1.0)).unwrap();
    net.add_node(Node::free(0.0, 0.0)).unwrap();
    net.add_link(Link::new(0, 1, 1.0)).unwrap();
    net.add_link(Link::new(2, 3, 1.0)).unwrap();
    assert_eq!(
        Transient::new(&net, Scheme::CrankNicolson, 0.1).err(),
        Some(NetError::SingularAlgebraicSubnetwork { node: 2 })
    );
}

#[test]
fn algebraic_node_matches_series_reduced_network() {
    // C --g1-- A(C=0) --g2-- fixed equals C --g_series-- fixed.
    let (g1, g2) = (2.0, 6.0);
    let mut net = ThermalNetwork::new();
    net.add_node(Node::free(5.0, 0.0)).unwrap();
    net.add_node(Node::free(0.0, 0.0)).unwrap();
    net.add_node(Node::fixed(0.0)).unwrap();
    net.add_link(Link::new(0, 1, g1)).unwrap();
    net.add_link(Link::new(1, 2, g2)).unwrap();
    let reduced = single_rc(5.0, g1 * g2 / (g1 + g2));
    for scheme in [Scheme::BackwardEuler, Scheme::CrankNicolson] {
        let mut a = Transient::new(&net, scheme, 0.2).unwrap();
        let mut b = Transient::new(&reduced, scheme, 0.2).unwrap();
        a.set_temperatures(&[10.0, 123.0, 0.0]).unwrap();
        b.set_temperatures(&[10.0, 0.0]).unwrap();
        for _ in 0..30 {
            let ta = a.step()[0];
            let tb = b.step()[0];
            assert!((ta - tb).abs() < 1e-12, "{scheme:?}: {ta} vs {tb}");
            // The algebraic node sits on the series divider.
            let ti = a.temperatures()[1];
            assert!((ti - ta * g1 / (g1 + g2)).abs() < 1e-12);
        }
    }
}

#[test]
fn long_transient_converges_to_steady_state() {
    for (scheme, dt, steps) in [
        (Scheme::BackwardEuler, 0.5, 4000),
        (Scheme::CrankNicolson, 0.05, 20_000),
    ] {
        let net = random_network(20, 9, true);
        let steady = net.steady_state().unwrap();
        let mut tr = Transient::new(&net, scheme, dt).unwrap();
        tr.run(steps, |_, _, _| {});
        for (i, (&a, &b)) in tr.temperatures().iter().zip(&steady).enumerate() {
            assert!(
                (a - b).abs() < 1e-7 * b.abs(),
                "{scheme:?} node {i}: {a} vs {b}"
            );
        }
    }
}

#[test]
fn run_reports_each_step_to_the_observer() {
    let net = single_rc(1.0, 1.0);
    let mut tr = Transient::new(&net, Scheme::BackwardEuler, 0.25).unwrap();
    tr.set_temperatures(&[1.0, 0.0]).unwrap();
    let mut seen = Vec::new();
    let last = tr
        .run(4, |step, time, temps| seen.push((step, time, temps[0])))
        .to_vec();
    assert_eq!(seen.len(), 4);
    for (k, &(step, time, _)) in seen.iter().enumerate() {
        assert_eq!(step, k as u64 + 1);
        assert_eq!(time, 0.25 * (k as f64 + 1.0));
    }
    assert_eq!(seen[3].2, last[0]);
    assert_eq!(tr.steps(), 4);
    assert_eq!(tr.time(), 1.0);
    assert_eq!(tr.scheme(), Scheme::BackwardEuler);
}

#[test]
fn results_are_bitwise_deterministic() {
    let run = || {
        let net = random_network(35, 42, true);
        let steady = net.steady_state().unwrap();
        let mut tr = Transient::new(&net, Scheme::CrankNicolson, 0.1).unwrap();
        let mut trace = Vec::new();
        tr.run(200, |_, _, t| trace.push(t[5].to_bits()));
        (
            steady.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            trace,
            tr.energy_balance_residual().to_bits(),
        )
    };
    assert_eq!(run(), run());
}

#[test]
fn errors_display_their_context() {
    let msg = NetError::NodeOutOfRange {
        link: 3,
        node: 9,
        node_count: 4,
    }
    .to_string();
    assert!(msg.contains("link 3") && msg.contains("node 9"), "{msg}");
    let err: Box<dyn std::error::Error> = Box::new(NetError::FloatingSubnetwork { node: 2 });
    assert!(err.to_string().contains("node 2"));
}

// ------------------------------------------------- overflow regressions (HR-G2302)

/// Free node 0 between fixed nodes at ±1e200 through `g = 1e200` links: every
/// input is finite, but each link flow overflows to ±inf.
fn overflowing_flow_network() -> (ThermalNetwork, Vec<f64>) {
    let mut net = ThermalNetwork::new();
    net.add_node(Node::free(1.0, 0.0)).unwrap();
    net.add_node(Node::fixed(1e200)).unwrap();
    net.add_node(Node::fixed(-1e200)).unwrap();
    net.add_link(Link::new(0, 1, 1e200)).unwrap();
    net.add_link(Link::new(0, 2, 1e200)).unwrap();
    (net, vec![0.0, 1e200, -1e200])
}

#[test]
fn heat_flow_overflow_is_rejected() {
    let (net, temps) = overflowing_flow_network();
    assert_eq!(net.heat_flow(0, &temps), Err(NetError::NonFiniteSystem));
    assert_eq!(net.heat_flow(1, &temps), Err(NetError::NonFiniteSystem));
}

#[test]
fn net_heat_into_overflow_is_rejected() {
    let (net, temps) = overflowing_flow_network();
    assert_eq!(net.net_heat_into(&temps), Err(NetError::NonFiniteSystem));
}

#[test]
fn net_heat_into_rejects_overflowing_sum_of_finite_flows() {
    // Each link flow is 1e308 (finite), but node 0 receives 2e308 = inf.
    let mut net = ThermalNetwork::new();
    net.add_node(Node::free(1.0, 0.0)).unwrap();
    net.add_node(Node::fixed(1e308)).unwrap();
    net.add_node(Node::fixed(1e308)).unwrap();
    net.add_link(Link::new(0, 1, 1.0)).unwrap();
    net.add_link(Link::new(0, 2, 1.0)).unwrap();
    let temps = [0.0, 1e308, 1e308];
    assert_eq!(net.heat_flow(0, &temps), Ok(-1e308));
    assert_eq!(net.net_heat_into(&temps), Err(NetError::NonFiniteSystem));
    assert_eq!(
        net.steady_state_residual(&temps),
        Err(NetError::NonFiniteSystem)
    );
}

#[test]
fn steady_state_residual_does_not_swallow_nan() {
    // Before the fix the NaN residual at node 0 was folded away to Ok(0.0).
    let (net, temps) = overflowing_flow_network();
    assert_eq!(
        net.steady_state_residual(&temps),
        Err(NetError::NonFiniteSystem)
    );
}

#[test]
fn overflowing_total_source_power_is_rejected() {
    let mut net = ThermalNetwork::new();
    net.add_node(Node::free(1.0, 1e308)).unwrap();
    net.add_node(Node::free(1.0, 1e308)).unwrap();
    net.add_node(Node::fixed(0.0)).unwrap();
    net.add_link(Link::new(0, 2, 1.0)).unwrap();
    net.add_link(Link::new(1, 2, 1.0)).unwrap();
    for scheme in [Scheme::BackwardEuler, Scheme::CrankNicolson] {
        assert_eq!(
            Transient::new(&net, scheme, 1.0).err(),
            Some(NetError::NonFiniteSystem)
        );
    }
}

#[test]
fn overflowing_stored_energy_is_rejected_and_rolled_back() {
    let net = single_rc(1e300, 1.0);
    let mut tr = Transient::new(&net, Scheme::BackwardEuler, 1.0).unwrap();
    tr.step();
    let before = tr.temperatures().to_vec();
    let steps = tr.steps();
    // C * T = 1e300 * 1e100 overflows.
    assert_eq!(
        tr.set_temperatures(&[1e100, 0.0]),
        Err(NetError::NonFiniteSystem)
    );
    assert_eq!(tr.temperatures(), &before[..]);
    assert_eq!(tr.steps(), steps);
    assert!(tr.energy_balance_residual().is_finite());
}
