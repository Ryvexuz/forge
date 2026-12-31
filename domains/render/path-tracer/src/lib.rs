//! Broadsword Node 3.5 Path Tracer (`path-tracer`).
//!
//! Strict Rust `std`-only physically based BVH + NEE + MIS path tracer, joint edge-aware
//! à-trous denoiser, and Khronos metallic-roughness real-time material parity judge.

pub mod accel;
pub mod bvh;
pub mod camera;
mod cleaning;
pub mod color_pipeline;
pub mod config;
pub mod cpu_rt;
pub mod denoise;
pub mod env;
pub mod hair;
pub mod hash;
pub mod integrator;
pub mod light_tree;
pub mod low_discrepancy;
pub mod material;
pub mod math;
pub mod parity;
pub mod sampling;
pub mod scene;
pub mod sss;
pub mod studio;
pub mod studio_bvh;
pub mod texture;
pub mod tree;
pub mod tree_accel;
mod tree_build;
pub mod usd_rt;
mod wide;
