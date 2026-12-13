//! A phase-keyed biped. All sampling is by absolute timeline tick, including foot plants.
use animation_core::{
    clip::blend_poses,
    math::{Quat as Rotation, Transform},
    skeleton::Pose,
};
use timeline::{
    anim::AnimationDriver,
    driver::TrackDriver,
    time::{Rate, TICKS_PER_SECOND, Time},
    track::{Channel, Clip, Interp, Keyframe, Timeline, Track},
};

use crate::{
    ClipKey, LocalPose, Quat, RigProject, SkinWeightTable, Vec3, WalkClip, WorldPose,
    default_biped_mesh_vertices, default_biped_skeleton, solve_two_bone_ik,
};

mod format;

#[derive(Debug, Clone, PartialEq)]
pub struct RigSequence {
    pub rig: RigProject,
    pub run: WalkClip,
    pub vertices: Vec<Vec3>,
    /// Rise per metre along world +Z. The surface passes through the origin.
    pub grade: f64,
    pub timeline: Timeline,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RigFrame {
    pub time: Time,
    pub world: Vec<WorldPose>,
    pub vertices: Vec<Vec3>,
    /// True when the left or right foot is planted, respectively.
    pub planted: [bool; 2],
}

const CONTROLS: [&str; 4] = ["gait.cycles", "gait.run", "pelvis.height", "spine.twist"];

impl RigSequence {
    /// A four-second walk-to-run with editable phase, blend, hip and spine keys.
    pub fn biped() -> Result<Self, String> {
        let skeleton = default_biped_skeleton();
        let vertices = default_biped_mesh_vertices(&skeleton);
        let weights = SkinWeightTable::bind_by_distance(&skeleton, &vertices, vertices.len())
            .map_err(|e| e.to_string())?;
        let rig = RigProject {
            skeleton,
            weights,
            clip: WalkClip::authored_biped_walk(1.),
        };
        let mut run = WalkClip::authored_biped_walk(2. / 3.);
        for k in &mut run.keys {
            k.arm_swing_l *= 1.8;
            k.arm_swing_r *= 1.8;
            k.spine_twist *= 1.4;
            k.pelvis_offset.y = 1.5 * k.pelvis_offset.y + 0.02;
            k.foot_l_z *= 1.25;
            k.foot_r_z *= 1.25;
        }
        let channels = CONTROLS
            .iter()
            .zip([[0., 1., 3.5, 5.], [0., 0., 1., 1.], [0.; 4], [0.; 4]])
            .map(|(name, values)| Channel {
                target: (*name).into(),
                keys: [0, 1, 3, 4]
                    .into_iter()
                    .zip(values)
                    .map(|(t, value)| Keyframe {
                        time: Time(t * TICKS_PER_SECOND),
                        value,
                        interp: Interp::Linear,
                        handles: None,
                    })
                    .collect(),
            })
            .collect();
        let clip = Clip {
            start: Time(0),
            len: Time(4 * TICKS_PER_SECOND + 1),
            source: "biped".into(),
            source_offset: Time(0),
            name: "Walk to run".into(),
        };
        Ok(Self {
            rig,
            run,
            vertices,
            grade: 0.12,
            timeline: Timeline {
                tracks: vec![Track {
                    id: 1,
                    kind: "animation".into(),
                    name: "Locomotion".into(),
                    clips: vec![clip],
                    channels,
                }],
            },
        })
    }
}

impl RigSequence {
    fn driver(&self) -> Result<AnimationDriver, String> {
        let skel = &self.rig.skeleton;
        skel.validate(256).map_err(|e| e.to_string())?;
        // This editor targets the canonical biped bind pose, whose IK chains
        // and control axes are known. Do not guess a mapping for imported rigs.
        if *skel != default_biped_skeleton() {
            return Err("unmapped biped joint or bind transform".into());
        }
        let w = &self.rig.weights;
        if w.vertex_count != self.vertices.len()
            || w.bone_count != skel.bones.len()
            || self.vertices.is_empty()
            || self.vertices.len() > 100_000
            || self
                .vertices
                .iter()
                .any(|v| !v.is_finite() || v.length() > 100.)
            || w.influences.iter().any(|v| {
                v.len() > w.bone_count
                    || v.iter()
                        .enumerate()
                        .any(|(i, b)| v[..i].iter().any(|a| a.bone == b.bone))
            })
        {
            return Err("invalid biped bind vertices or weights".into());
        }
        w.validate(1e-6).map_err(|e| e.to_string())?;
        if !(-0.2..=0.2).contains(&self.grade) {
            return Err("grade outside -0.2 to 0.2".into());
        }
        validate_clip(&self.rig.clip)?;
        validate_clip(&self.run)?;
        let [track] = self.timeline.tracks.as_slice() else {
            return Err("expected one biped track".into());
        };
        let [clip] = track.clips.as_slice() else {
            return Err("expected one motion interval".into());
        };
        if track.kind != "animation"
            || clip.source != "biped"
            || track.channels.len() != CONTROLS.len()
            || track.name.is_empty()
            || clip.name.is_empty()
            || track.name.len() > 4096
            || clip.name.len() > 4096
            || track
                .name
                .chars()
                .chain(clip.name.chars())
                .any(char::is_control)
            || clip.source_offset != Time(0)
            || clip.len.0 > 3600 * TICKS_PER_SECOND
        {
            return Err("invalid rig track".into());
        }
        let mut channels = Vec::new();
        for (name, (min, max)) in
            CONTROLS
                .into_iter()
                .zip([(0., 10000.), (0., 1.), (-0.1, 0.1), (-1., 1.)])
        {
            let channel = track
                .channels
                .iter()
                .find(|ch| ch.target == name)
                .ok_or_else(|| format!("missing control {name}"))?;
            if channel.keys.len() > 4096
                || channel.keys.iter().any(|k| {
                    k.time.0 < 0
                        || k.time.0 >= clip.len.0
                        || !(min..=max).contains(&k.value)
                        || !matches!(k.interp, Interp::Linear | Interp::Step)
                        || k.handles.is_some()
                })
            {
                return Err(format!("invalid scalar key for {name}"));
            }
            channels.push(channel.clone());
        }
        AnimationDriver::new(clip.clone(), channels)
            .map_err(|e| format!("invalid rig timeline: {e:?}"))
    }

    pub fn sample(&self, time: Time) -> Result<RigFrame, String> {
        self.pose(&self.driver()?, time)
    }

    /// Bake a bounded frame range at exact rational-rate positions. Scrubbing
    /// and export share the same stateless evaluation and cannot inherit a lock.
    pub fn export_frames(
        &self,
        first: i64,
        count: usize,
        rate: Rate,
    ) -> Result<Vec<RigFrame>, String> {
        let driver = self.driver()?;
        if !(1..=10000).contains(&count) || count * self.vertices.len() > 1_000_000 {
            return Err("frame export exceeds sample budget".into());
        }
        (0..count)
            .map(|i| {
                let n = first.checked_add(i as i64).ok_or("frame number overflow")?;
                let time = Time::from_frames(n, rate).map_err(|e| format!("frame time: {e:?}"))?;
                self.pose(&driver, time)
            })
            .collect()
    }

    fn pose(&self, driver: &AnimationDriver, time: Time) -> Result<RigFrame, String> {
        let end = time.checked_add(Time(1)).map_err(|_| "tick overflow")?;
        let mut controls = [0.; 4];
        driver
            .evaluate(time..end, &mut controls)
            .map_err(|e| format!("sample outside rig track: {e:?}"))?;
        let [cycles, run, height, twist] = controls;
        let sample = |clip: &WalkClip| {
            clip.sample_key(cycles.fract() * clip.period)
                .map_err(|e| e.to_string())
        };
        let walk = sample(&self.rig.clip)?;
        let sprint = sample(&self.run)?;
        let skel = &self.rig.skeleton;
        let pose = |k: ClipKey| {
            let mut locals: Vec<_> = skel
                .bones
                .iter()
                .map(|b| Transform {
                    translation: b.rest_local_pos,
                    ..Default::default()
                })
                .collect();
            locals[0].translation += k.pelvis_offset;
            for (bone, axis, value) in [
                (1, Vec3::new(0., 1., 0.), k.spine_twist + twist),
                (4, Vec3::new(1., 0., 0.), k.arm_swing_l),
                (6, Vec3::new(1., 0., 0.), k.arm_swing_r),
            ] {
                locals[bone].rotation = Rotation(Quat::from_axis_angle(axis, value));
            }
            Pose { locals }
        };
        let blended = blend_poses(&pose(walk), &pose(sprint), run).map_err(|e| e.to_string())?;
        let mut locals: Vec<_> = blended
            .locals
            .into_iter()
            .map(|v| LocalPose {
                pos: v.translation,
                rot: v.rotation.0,
            })
            .collect();

        const STRIDE: f64 = 0.6;
        let travel = cycles * STRIDE;
        locals[0].pos += Vec3::new(0., travel * self.grade + height, travel);
        let mut planted = [false; 2];
        let tilt = Quat::from_axis_angle(Vec3::new(1., 0., 0.), -self.grade.atan());
        for (side, (foot, x, center, a, b)) in [
            (10, -0.11, 0.75, walk.foot_l_z, sprint.foot_l_z),
            (13, 0.11, 0.25, walk.foot_r_z, sprint.foot_r_z),
        ]
        .into_iter()
        .enumerate()
        {
            // Positions are analytical in cycle space. A planted foot keeps a
            // constant world anchor even when scrubbing or changing speed.
            let anchor = (cycles - center).floor() + center;
            let half = 0.25 - 0.07 * run;
            let u = ((cycles - anchor - half) / (1. - 2. * half)).clamp(0., 1.);
            planted[side] = u == 0. || u == 1.;
            let lift = if planted[side] {
                0.
            } else {
                (u * std::f64::consts::PI).sin().powi(2)
            };
            let z = STRIDE * (anchor + u * u * (3. - 2. * u)) + lift * (a + (b - a) * run) * 0.25;
            let target = Vec3::new(x, z * self.grade + lift * (0.09 + run * 0.08), z);
            solve_two_bone_ik(
                skel,
                &mut locals,
                foot - 2,
                foot - 1,
                foot,
                target,
                Vec3::new(0., 0., 1.),
            )
            .map_err(|e| e.to_string())?;
            let joints = skel.eval_world_poses(&locals).map_err(|e| e.to_string())?;
            if (joints[foot].pos - target).length() > 1e-6 {
                return Err(format!(
                    "unreachable {} target at tick {}",
                    skel.bones[foot].name, time.0
                ));
            }
            locals[foot].rot = joints[foot - 1].rot.conjugate() * tilt;
        }
        let world = skel.eval_world_poses(&locals).map_err(|e| e.to_string())?;
        let rest = skel
            .eval_world_poses(&skel.rest_local_poses())
            .map_err(|e| e.to_string())?;
        let vertices = self
            .rig
            .weights
            .deform_lbs(&self.vertices, &rest, &world)
            .map_err(|e| e.to_string())?;
        Ok(RigFrame {
            time,
            world,
            vertices,
            planted,
        })
    }
}

fn validate_clip(clip: &WalkClip) -> Result<(), String> {
    if !(0.01..=60.).contains(&clip.period) || !(5..=4097).contains(&clip.keys.len()) {
        return Err("invalid gait period or key count".into());
    }
    let values = |k: &ClipKey| {
        [
            k.pelvis_offset.x,
            k.pelvis_offset.y,
            k.pelvis_offset.z,
            k.spine_twist,
            k.arm_swing_l,
            k.arm_swing_r,
            k.foot_l_z,
            k.foot_r_z,
        ]
    };
    let last = clip.keys.len() - 1;
    for (i, k) in clip.keys.iter().enumerate() {
        let expected = i as f64 / last as f64 * clip.period;
        if (i == 0 && k.time != 0.0)
            || (i == last && k.time != clip.period)
            || !k.time.is_finite()
            || (k.time - expected).abs() > 1e-10
            || values(k).iter().any(|x| !x.is_finite() || x.abs() > 4.)
            || k.pelvis_offset.length() > 0.3
        {
            return Err(format!("invalid or nonuniform gait key {i}"));
        }
    }
    if values(&clip.keys[0])
        .into_iter()
        .zip(values(&clip.keys[last]))
        .any(|(a, b)| (a - b).abs() > 1e-9)
    {
        return Err("gait endpoints disagree".into());
    }
    Ok(())
}
