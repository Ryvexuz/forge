//! Node 3.9: Biped rigging, skinning weights, constraints, project persistence, and walk evaluation.

pub mod config;
pub mod constraints;
pub mod dqs;
pub mod fabrik;
pub mod limits;
pub mod project;
pub mod sequence;
pub mod skeleton;
pub mod walk;
pub mod weights;

pub use config::{ConfigError, RiggingConfig};
pub use constraints::{apply_constraints, quat_from_to, solve_two_bone_ik, ConstraintError, RigConstraint};
pub use dqs::{deform_dqs, invert_world_pose, invert_world_poses, DualQuat};
pub use limits::{
    clamp_pose_to_limits, swing_twist_decompose, JointLimits, LimitClampReport, LimitError,
    SwingTwist,
};
pub use project::{ProjectError, RigProject};
pub use sequence::{RigFrame, RigSequence};
pub use skeleton::{default_biped_skeleton, Bone, LocalPose, Quat, RigError, Skeleton, Vec3, WorldPose};
pub use walk::{evaluate_walk_pose, swing_height, verify_authored_walk, ClipKey, WalkClip, WalkError, WalkReport};
pub use weights::{default_biped_mesh_vertices, BoneInfluence, SkinWeightTable, WeightError};
