use crate::support::*;
use animation_core::clip::SampledClip;
use animation_core::graph_def::*;
use animation_core::math::{Quat, Vec3};

fn held(name: &str, arm: f64, hips: f64) -> SampledClip {
    clip(
        name,
        1.0,
        vec![
            roll("arm", &[(0.0, arm)]),
            translation("hips", &[(0.0, [hips, 1.0, 0.0])]),
        ],
    )
}

fn graph(upper: LayerDef, moves: &str) -> GraphDef {
    GraphDef {
        parameters: vec![float("aim", 1.0)],
        clips: vec![clip_def("base", true), clip_def(moves, true)],
        machines: vec![
            machine("main", vec![clip_state("base")], Vec::new()),
            machine("upper", vec![clip_state(moves)], Vec::new()),
        ],
        layers: vec![layer("base", "main"), upper],
        ..GraphDef::default()
    }
}

fn expect_arm(c: &Character, degrees: f64) {
    let wanted = Quat::from_axis_angle(Vec3::Z, degrees.to_radians());
    close(c.local(ARM).rotation.angle_between(wanted), 0.0, 1e-6);
}

#[test]
fn a_masked_layer_replaces_only_its_joints() {
    for (weight, aim, arm) in [(1.0, 1.0, 90.0), (0.5, 1.0, 60.0), (1.0, 0.25, 45.0)] {
        let mut upper = layer("upper", "upper");
        upper.mask = vec![MaskDef {
            joint: "spine".into(),
            weight: 1.0,
            descendants: true,
        }];
        upper.weight = weight;
        upper.weight_param = Some("aim".into());
        let mut c = Character::new(
            &graph(upper, "wave"),
            &[held("base", 30.0, 0.1), held("wave", 90.0, 0.7)],
        );
        c.set("aim", aim);
        c.step(0.1);
        expect_arm(&c, arm);
        close(c.local(HIPS).translation.x, 0.1, 1e-12);
    }
}

/// Arm from 10 to 30 degrees and hips from 0.2 to 0.6 over half a second.
fn lean() -> SampledClip {
    clip(
        "lean",
        1.0,
        vec![
            roll("arm", &[(0.0, 10.0), (0.5, 30.0), (1.0, 10.0)]),
            translation(
                "hips",
                &[
                    (0.0, [0.2, 1.0, 0.0]),
                    (0.5, [0.6, 1.0, 0.0]),
                    (1.0, [0.2, 1.0, 0.0]),
                ],
            ),
        ],
    )
}

#[test]
fn an_additive_layer_adds_the_difference_from_its_reference() {
    for (reference, weight, arm, hips) in [
        // 30 + (30 - 10), 0.1 + (0.6 - 0.2).
        (AdditiveReference::ClipStart, 1.0, 50.0, 0.5),
        (AdditiveReference::ClipStart, 0.5, 40.0, 0.3),
        // The rest pose has no roll and the hips at x = 0.
        (AdditiveReference::RestPose, 1.0, 60.0, 0.7),
    ] {
        let mut upper = layer("upper", "upper");
        upper.mode = LayerMode::Additive(reference);
        upper.weight = weight;
        let mut c = Character::new(&graph(upper, "lean"), &[held("base", 30.0, 0.1), lean()]);
        c.step(0.5);
        expect_arm(&c, arm);
        close(c.local(HIPS).translation.x, hips, 1e-12);
        close(c.local(HIPS).translation.y, 1.0, 1e-12);
        close(c.local(HIPS).scale.x, 1.0, 1e-12);
    }
}
