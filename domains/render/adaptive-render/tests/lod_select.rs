//! Integration tests for `adaptive_render::lod_select`.

use std::f64::consts::PI;

use adaptive_render::lod_select::{
    LodChain, LodError, LodLevel, LodPolicy, ViewParams, plan_budget, projected_error_px, select,
};

fn level(geometric_error: f64, triangle_count: u64) -> LodLevel {
    LodLevel {
        geometric_error,
        triangle_count,
    }
}

/// Finest (0) to coarsest (3).
fn chain() -> LodChain {
    LodChain::new(vec![
        level(0.0, 10_000),
        level(0.01, 2_500),
        level(0.04, 600),
        level(0.16, 150),
    ])
    .expect("valid chain")
}

fn view() -> ViewParams {
    ViewParams {
        viewport_height_px: 1080.0,
        vertical_fov_rad: PI / 3.0,
    }
}

fn policy(max_pixel_error: f64, hysteresis: f64) -> LodPolicy {
    LodPolicy {
        max_pixel_error,
        hysteresis,
    }
}

/// Distance at which `geom_err` projects to exactly `px` pixels.
fn distance_for(geom_err: f64, px: f64, v: &ViewParams) -> f64 {
    geom_err * v.viewport_height_px / (2.0 * px * (v.vertical_fov_rad / 2.0).tan())
}

fn plan_tris(chains: &[(&LodChain, f64)], plan: &[usize]) -> u64 {
    chains
        .iter()
        .zip(plan)
        .map(|((c, _), &l)| c.levels()[l].triangle_count)
        .sum()
}

#[test]
fn projected_error_matches_closed_form() {
    let v = view();
    let got = projected_error_px(0.05, 12.5, &v).unwrap();
    let expected = 0.05 * 1080.0 / (2.0 * 12.5 * (PI / 6.0).tan());
    assert!(
        (got - expected).abs() <= 1e-12 * expected,
        "{got} vs {expected}"
    );
    // tan(pi/6) = 1/sqrt(3): independent check of the constant.
    let manual = 0.05 * 1080.0 * 3.0_f64.sqrt() / 25.0;
    assert!((got - manual).abs() <= 1e-9, "{got} vs {manual}");
}

#[test]
fn doubling_distance_halves_error() {
    let v = view();
    for &d in &[0.5, 3.0, 17.0, 250.0] {
        let near = projected_error_px(0.02, d, &v).unwrap();
        let far = projected_error_px(0.02, 2.0 * d, &v).unwrap();
        assert!((near / far - 2.0).abs() < 1e-12, "d={d}: {near} / {far}");
    }
}

#[test]
fn zero_distance_is_infinite_and_selects_finest() {
    let v = view();
    assert_eq!(projected_error_px(0.01, 0.0, &v).unwrap(), f64::INFINITY);
    assert_eq!(projected_error_px(0.0, 0.0, &v).unwrap(), 0.0);
    let c = chain();
    assert_eq!(select(&c, 0.0, &v, &policy(1.0, 0.0), None).unwrap(), 0);
    assert_eq!(select(&c, 0.0, &v, &policy(1.0, 0.25), Some(3)).unwrap(), 0);
}

#[test]
fn far_distance_selects_coarsest() {
    let c = chain();
    let v = view();
    assert_eq!(select(&c, 1.0e6, &v, &policy(1.0, 0.0), None).unwrap(), 3);
    assert_eq!(
        select(&c, 1.0e6, &v, &policy(1.0, 0.5), Some(0)).unwrap(),
        3
    );
}

#[test]
fn stateless_selection_steps_through_levels() {
    let c = chain();
    let v = view();
    let p = policy(1.0, 0.0);
    // Midway between level transitions for a 1px threshold.
    let d1 = distance_for(0.01, 1.0, &v);
    let d2 = distance_for(0.04, 1.0, &v);
    let d3 = distance_for(0.16, 1.0, &v);
    assert_eq!(select(&c, d1 * 0.5, &v, &p, None).unwrap(), 0);
    assert_eq!(select(&c, (d1 + d2) * 0.5, &v, &p, None).unwrap(), 1);
    assert_eq!(select(&c, (d2 + d3) * 0.5, &v, &p, None).unwrap(), 2);
    assert_eq!(select(&c, d3 * 2.0, &v, &p, None).unwrap(), 3);
}

#[test]
fn threshold_boundary_is_inclusive() {
    let c = chain();
    let v = view();
    let d = 10.0;
    let level2_px = projected_error_px(0.04, d, &v).unwrap();
    assert_eq!(select(&c, d, &v, &policy(level2_px, 0.0), None).unwrap(), 2);
    let just_below = f64::from_bits(level2_px.to_bits() - 1);
    assert_eq!(
        select(&c, d, &v, &policy(just_below, 0.0), None).unwrap(),
        1
    );
}

#[test]
fn hysteresis_holds_previous_inside_band() {
    let c = chain();
    let v = view();
    let p = policy(1.0, 0.25);
    // Level 2 projects to 0.9px: within [0.75, 1.0], so stateless coarsens but history holds.
    let d = distance_for(0.04, 0.9, &v);
    assert_eq!(select(&c, d, &v, &p, None).unwrap(), 2);
    assert_eq!(select(&c, d, &v, &p, Some(1)).unwrap(), 1);
}

#[test]
fn hysteresis_releases_outside_band() {
    let c = chain();
    let v = view();
    let p = policy(1.0, 0.25);
    // Level 2 projects to 0.6px < 0.75px: coarsen despite history.
    let d = distance_for(0.04, 0.6, &v);
    assert_eq!(select(&c, d, &v, &p, Some(1)).unwrap(), 2);
    // Previous level exceeding the threshold refines immediately.
    let d_close = distance_for(0.04, 1.2, &v);
    assert_eq!(select(&c, d_close, &v, &p, Some(2)).unwrap(), 1);
}

#[test]
fn hysteresis_coarsens_multiple_levels_when_released() {
    let c = chain();
    let v = view();
    let p = policy(1.0, 0.25);
    let d = distance_for(0.16, 0.5, &v);
    assert_eq!(select(&c, d, &v, &p, Some(0)).unwrap(), 3);
}

#[test]
fn zero_hysteresis_matches_stateless() {
    let c = chain();
    let v = view();
    let p = policy(1.0, 0.0);
    for step in 0..200 {
        let d = 0.05 + f64::from(step) * 0.5;
        let stateless = select(&c, d, &v, &p, None).unwrap();
        for prev in 0..c.len() {
            assert_eq!(
                select(&c, d, &v, &p, Some(prev)).unwrap(),
                stateless,
                "d={d}"
            );
        }
    }
}

#[test]
fn no_oscillation_over_ping_pong_sweep() {
    let c = chain();
    let v = view();
    let p = policy(1.0, 0.2);
    // Hover around the level 1 <-> 2 transition with an amplitude inside the hysteresis band.
    let pivot = distance_for(0.04, 1.0, &v);
    let mut current = select(&c, pivot * 0.95, &v, &p, None).unwrap();
    assert_eq!(current, 1);
    let mut switches = 0;
    for i in 0..400 {
        let wobble = if i % 2 == 0 { 0.95 } else { 1.1 };
        let next = select(&c, pivot * wobble, &v, &p, Some(current)).unwrap();
        if next != current {
            switches += 1;
        }
        current = next;
    }
    assert_eq!(switches, 0, "level popped inside the hysteresis band");

    // Without hysteresis the same sweep pops on every step.
    let p0 = policy(1.0, 0.0);
    let mut current = 1;
    let mut switches0 = 0;
    for i in 0..400 {
        let wobble = if i % 2 == 0 { 0.95 } else { 1.1 };
        let next = select(&c, pivot * wobble, &v, &p0, Some(current)).unwrap();
        if next != current {
            switches0 += 1;
        }
        current = next;
    }
    assert!(switches0 > 300, "{switches0}");
}

#[test]
fn monotone_sweep_switches_each_level_once() {
    let c = chain();
    let v = view();
    let p = policy(1.0, 0.3);
    let mut current = None;
    let mut seen = Vec::new();
    for step in 0..2000 {
        let d = 0.01 + f64::from(step) * 0.2;
        let next = select(&c, d, &v, &p, current).unwrap();
        if current != Some(next) {
            seen.push(next);
        }
        current = Some(next);
    }
    assert_eq!(seen, vec![0, 1, 2, 3]);
}

#[test]
fn out_of_range_previous_is_ignored() {
    let c = chain();
    let v = view();
    let p = policy(1.0, 0.25);
    let d = distance_for(0.04, 0.9, &v);
    assert_eq!(
        select(&c, d, &v, &p, Some(99)).unwrap(),
        select(&c, d, &v, &p, None).unwrap()
    );
}

#[test]
fn chain_validation_errors() {
    assert_eq!(LodChain::new(vec![]), Err(LodError::EmptyChain));
    assert_eq!(
        LodChain::new(vec![level(f64::NAN, 10)]),
        Err(LodError::NonFinite)
    );
    assert_eq!(
        LodChain::new(vec![level(0.0, 10), level(f64::INFINITY, 5)]),
        Err(LodError::NonFinite)
    );
    assert_eq!(
        LodChain::new(vec![level(-0.1, 10)]),
        Err(LodError::NonMonotonicError)
    );
    assert_eq!(
        LodChain::new(vec![level(0.1, 10), level(0.1, 5)]),
        Err(LodError::NonMonotonicError)
    );
    assert_eq!(
        LodChain::new(vec![level(0.2, 10), level(0.1, 5)]),
        Err(LodError::NonMonotonicError)
    );
    assert_eq!(
        LodChain::new(vec![level(0.1, 10), level(0.2, 10)]),
        Err(LodError::NonMonotonicTriangles)
    );
    assert_eq!(
        LodChain::new(vec![level(0.1, 10), level(0.2, 20)]),
        Err(LodError::NonMonotonicTriangles)
    );
}

#[test]
fn view_validation_errors() {
    let c = chain();
    let p = policy(1.0, 0.1);
    let bad = |viewport_height_px: f64, vertical_fov_rad: f64| ViewParams {
        viewport_height_px,
        vertical_fov_rad,
    };
    for (v, err) in [
        (bad(1080.0, 0.0), LodError::BadFov),
        (bad(1080.0, -0.5), LodError::BadFov),
        (bad(1080.0, PI), LodError::BadFov),
        (bad(1080.0, 4.0), LodError::BadFov),
        (bad(1080.0, f64::NAN), LodError::NonFinite),
        (bad(0.0, 1.0), LodError::BadViewport),
        (bad(-10.0, 1.0), LodError::BadViewport),
        (bad(f64::INFINITY, 1.0), LodError::NonFinite),
    ] {
        assert_eq!(projected_error_px(0.1, 1.0, &v), Err(err), "{v:?}");
        assert_eq!(select(&c, 1.0, &v, &p, None), Err(err), "{v:?}");
        assert_eq!(plan_budget(&[(&c, 1.0)], &v, 1000), Err(err), "{v:?}");
    }
}

#[test]
fn policy_validation_errors() {
    let c = chain();
    let v = view();
    for (p, err) in [
        (policy(0.0, 0.1), LodError::BadThreshold),
        (policy(-1.0, 0.1), LodError::BadThreshold),
        (policy(f64::NAN, 0.1), LodError::NonFinite),
        (policy(f64::INFINITY, 0.1), LodError::NonFinite),
        (policy(1.0, 1.0), LodError::BadHysteresis),
        (policy(1.0, -0.01), LodError::BadHysteresis),
        (policy(1.0, f64::NAN), LodError::NonFinite),
    ] {
        assert_eq!(select(&c, 1.0, &v, &p, Some(1)), Err(err), "{p:?}");
    }
}

#[test]
fn distance_and_error_validation_errors() {
    let c = chain();
    let v = view();
    let p = policy(1.0, 0.1);
    assert_eq!(
        projected_error_px(0.1, -1.0, &v),
        Err(LodError::NegativeDistance)
    );
    assert_eq!(
        projected_error_px(0.1, f64::NAN, &v),
        Err(LodError::NonFinite)
    );
    assert_eq!(
        projected_error_px(f64::INFINITY, 1.0, &v),
        Err(LodError::NonFinite)
    );
    assert_eq!(
        projected_error_px(-0.1, 1.0, &v),
        Err(LodError::NonMonotonicError)
    );
    assert_eq!(
        select(&c, -0.001, &v, &p, None),
        Err(LodError::NegativeDistance)
    );
    assert_eq!(
        select(&c, f64::INFINITY, &v, &p, None),
        Err(LodError::NonFinite)
    );
    assert_eq!(
        plan_budget(&[(&c, 1.0), (&c, -2.0)], &v, 1_000_000),
        Err(LodError::NegativeDistance)
    );
    assert_eq!(
        plan_budget(&[(&c, f64::NAN)], &v, 1_000_000),
        Err(LodError::NonFinite)
    );
}

#[test]
fn errors_display_distinct_messages() {
    let all = [
        LodError::EmptyChain,
        LodError::NonFinite,
        LodError::NonMonotonicError,
        LodError::NonMonotonicTriangles,
        LodError::BadFov,
        LodError::BadViewport,
        LodError::BadThreshold,
        LodError::BadHysteresis,
        LodError::NegativeDistance,
    ];
    let mut messages: Vec<String> = all.iter().map(ToString::to_string).collect();
    assert!(messages.iter().all(|m| !m.is_empty()));
    messages.sort();
    messages.dedup();
    assert_eq!(messages.len(), all.len());
    let boxed: Box<dyn std::error::Error> = Box::new(LodError::BadFov);
    assert!(boxed.to_string().contains("field of view"));
}

#[test]
fn single_level_chain() {
    let c = LodChain::new(vec![level(0.5, 42)]).unwrap();
    assert_eq!(c.len(), 1);
    assert!(!c.is_empty());
    assert_eq!(c.coarsest(), 0);
    let v = view();
    let p = policy(1.0, 0.5);
    for &d in &[0.0, 0.01, 5.0, 1.0e9] {
        assert_eq!(select(&c, d, &v, &p, None).unwrap(), 0);
        assert_eq!(select(&c, d, &v, &p, Some(0)).unwrap(), 0);
    }
    assert_eq!(plan_budget(&[(&c, 3.0)], &v, 1_000).unwrap(), vec![0]);
    assert_eq!(plan_budget(&[(&c, 3.0)], &v, 0).unwrap(), vec![0]);
}

#[test]
fn budget_exact_fit_refines() {
    let c = chain();
    let v = view();
    let objects = [(&c, 5.0)];
    // Coarsest 150; refining to level 2 costs exactly 450 more.
    assert_eq!(plan_budget(&objects, &v, 600).unwrap(), vec![2]);
    assert_eq!(plan_budget(&objects, &v, 599).unwrap(), vec![3]);
    assert_eq!(plan_budget(&objects, &v, 2_500).unwrap(), vec![1]);
    assert_eq!(plan_budget(&objects, &v, 10_000).unwrap(), vec![0]);
    assert_eq!(plan_budget(&objects, &v, 150).unwrap(), vec![3]);
}

#[test]
fn budget_too_small_returns_all_coarsest() {
    let c = chain();
    let v = view();
    let objects = [(&c, 1.0), (&c, 0.0), (&c, 30.0)];
    // All-coarsest needs 450 triangles.
    assert_eq!(plan_budget(&objects, &v, 449).unwrap(), vec![3, 3, 3]);
    assert_eq!(plan_budget(&objects, &v, 0).unwrap(), vec![3, 3, 3]);
}

#[test]
fn budget_is_monotone_and_never_exceeded() {
    let c = chain();
    let c2 = LodChain::new(vec![
        level(0.001, 50_000),
        level(0.02, 4_000),
        level(0.3, 300),
        level(2.0, 12),
    ])
    .unwrap();
    let v = view();
    let objects = [(&c, 4.0), (&c2, 9.0), (&c, 40.0), (&c2, 0.0), (&c, 2.0)];
    let mut previous = plan_budget(&objects, &v, 0).unwrap();
    for budget in (0..80_000u64).step_by(37) {
        let plan = plan_budget(&objects, &v, budget).unwrap();
        let used = plan_tris(&objects, &plan);
        let floor: u64 = objects
            .iter()
            .map(|(ch, _)| ch.levels()[ch.coarsest()].triangle_count)
            .sum();
        assert!(used <= budget.max(floor), "budget {budget} used {used}");
        for (i, (&now, &before)) in plan.iter().zip(&previous).enumerate() {
            assert!(now <= before, "object {i} coarsened at budget {budget}");
        }
        previous = plan;
    }
    // A huge budget reaches the finest level everywhere.
    assert_eq!(plan_budget(&objects, &v, u64::MAX).unwrap(), vec![0; 5]);
}

#[test]
fn budget_prefers_largest_error_reduction_per_triangle() {
    let c = chain();
    let v = view();
    // Near object gains far more pixels per triangle than the far one.
    let objects = [(&c, 200.0), (&c, 2.0)];
    // 300 coarsest + 450 for one level-3 -> level-2 refinement.
    assert_eq!(plan_budget(&objects, &v, 750).unwrap(), vec![3, 2]);
    // A zero-distance object has unbounded gain and is refined first.
    let objects = [(&c, 2.0), (&c, 0.0)];
    assert_eq!(plan_budget(&objects, &v, 750).unwrap(), vec![3, 2]);
}

#[test]
fn budget_tie_breaks_by_lowest_index_deterministically() {
    let c = chain();
    let v = view();
    let objects = [(&c, 7.0), (&c, 7.0), (&c, 7.0)];
    // 450 coarsest + one 450 refinement fits; a second does not.
    let first = plan_budget(&objects, &v, 900).unwrap();
    assert_eq!(first, vec![2, 3, 3]);
    assert_eq!(plan_budget(&objects, &v, 1_350).unwrap(), vec![2, 2, 3]);
    for _ in 0..50 {
        assert_eq!(plan_budget(&objects, &v, 900).unwrap(), first);
    }
}

#[test]
fn budget_empty_object_list() {
    let v = view();
    assert_eq!(plan_budget(&[], &v, 0).unwrap(), Vec::<usize>::new());
    assert_eq!(plan_budget(&[], &v, 1_000).unwrap(), Vec::<usize>::new());
}

fn assert_rel(got: f64, expected: f64, tol: f64) {
    assert!(
        got.is_finite() && (got - expected).abs() <= tol * expected.abs(),
        "got {got}, expected {expected}"
    );
}

fn wide_view() -> ViewParams {
    ViewParams {
        viewport_height_px: 1080.0,
        vertical_fov_rad: 2.0 * PI / 3.0,
    }
}

/// Every factor is tiny, so `geom_err * h` and `2 * d * tan(fov / 2)` both underflow to `0`.
fn tiny_view() -> ViewParams {
    ViewParams {
        viewport_height_px: 1e-200,
        vertical_fov_rad: 1e-200,
    }
}

#[test]
fn projection_survives_intermediate_overflow() {
    // `1e306 * 1080` and `2 * 1e308` both overflow; the true ratio is a few pixels.
    let wide = projected_error_px(1e306, 1e308, &wide_view()).unwrap();
    assert_rel(wide, 10.8 / (2.0 * (PI / 3.0).tan()), 1e-9);
    let narrow = projected_error_px(1e306, 1e308, &view()).unwrap();
    assert_rel(narrow, 10.8 / (2.0 * (PI / 6.0).tan()), 1e-9);
    // Linear in geometric error through the slow path as well.
    let tenth = projected_error_px(1e305, 1e308, &view()).unwrap();
    assert_rel(tenth, narrow / 10.0, 1e-9);
}

#[test]
fn projection_survives_intermediate_underflow() {
    // `1e-200 * 1e-200` and `2 * 1e-200 * tan(5e-201)` both underflow; the true ratio is 1.
    let got = projected_error_px(1e-200, 1e-200, &tiny_view()).unwrap();
    assert_rel(got, 1.0, 1e-9);
}

#[test]
fn projection_out_of_range_saturates_without_nan() {
    // True result ~1e-600 underflows to zero, ~1e600 overflows to infinity; never NaN.
    let tiny = projected_error_px(1e-300, 1e300, &view()).unwrap();
    assert_eq!(tiny, 0.0);
    let huge = projected_error_px(1e300, 1e-300, &view()).unwrap();
    assert_eq!(huge, f64::INFINITY);
    // A FOV whose half-angle tangent underflows to zero is infinitely narrow.
    let degenerate = ViewParams {
        viewport_height_px: 1080.0,
        vertical_fov_rad: f64::from_bits(1),
    };
    assert_eq!(
        projected_error_px(1.0, 1.0, &degenerate).unwrap(),
        f64::INFINITY
    );
}

#[test]
fn select_uses_rescaled_projection_on_extreme_inputs() {
    let huge = LodChain::new(vec![level(1e305, 1_000), level(1e306, 10)]).unwrap();
    // ~3.118 px (wide) and ~9.353 px (narrow) for the coarse level.
    assert_eq!(
        select(&huge, 1e308, &wide_view(), &policy(5.0, 0.0), None),
        Ok(1)
    );
    assert_eq!(
        select(&huge, 1e308, &view(), &policy(10.0, 0.0), None),
        Ok(1)
    );
    assert_eq!(
        select(&huge, 1e308, &view(), &policy(1.0, 0.0), None),
        Ok(0)
    );

    let tiny = LodChain::new(vec![level(1e-201, 100), level(1e-200, 10)]).unwrap();
    // Coarse level projects to 1 px, fine level to 0.1 px.
    assert_eq!(
        select(&tiny, 1e-200, &tiny_view(), &policy(5.0, 0.0), None),
        Ok(1)
    );
    assert_eq!(
        select(&tiny, 1e-200, &tiny_view(), &policy(1.0, 0.0), None),
        Ok(1)
    );
    assert_eq!(
        select(&tiny, 1e-200, &tiny_view(), &policy(0.5, 0.0), None),
        Ok(0)
    );
}

#[test]
fn budget_uses_rescaled_projection_on_extreme_inputs() {
    // Overflowing object gains ~8.4 px for 990 triangles; the ordinary near object gains
    // ~112 px for 450 triangles, so it must be refined first (a NaN gain used to win).
    let huge = LodChain::new(vec![level(1e305, 1_000), level(1e306, 10)]).unwrap();
    let c = chain();
    let v = view();
    let objects = [(&huge, 1e308), (&c, 1.0)];
    assert_eq!(plan_budget(&objects, &v, 610).unwrap(), vec![1, 2]);
    assert_eq!(plan_budget(&[(&huge, 1e308)], &v, 1_000).unwrap(), vec![0]);
    assert_eq!(plan_budget(&[(&huge, 1e308)], &v, 999).unwrap(), vec![1]);

    // Underflowing objects: the nearer one (index 1) has twice the gain and is refined first.
    let tiny = LodChain::new(vec![level(1e-201, 100), level(1e-200, 10)]).unwrap();
    let objects = [(&tiny, 2e-200), (&tiny, 1e-200)];
    assert_eq!(
        plan_budget(&objects, &tiny_view(), 110).unwrap(),
        vec![1, 0]
    );
    assert_eq!(
        plan_budget(&objects, &tiny_view(), 200).unwrap(),
        vec![0, 0]
    );
}
