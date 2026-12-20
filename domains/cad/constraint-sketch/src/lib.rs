//! Standard-library-only constraint-sketch skeleton.
//!
//! Geometry is the initial data layer; the remaining modules reserve the
//! planned constraint, solver, analysis, and file-format boundaries.

pub mod circle_tangents;
pub mod constraint;
pub mod diagnose;
pub mod dof;
pub mod fillet;
pub mod format;
pub mod geom;
pub mod region_props;
pub mod solve;
