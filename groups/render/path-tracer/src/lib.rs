//! Broadsword Node 3.5 Path Tracer (`path-tracer`).
//!
//! Strict Rust `std`-only physically based BVH + NEE + MIS path tracer, joint edge-aware
//! à-trous denoiser, and Khronos metallic-roughness real-time material parity judge.

pub mod bvh;
pub mod config;
pub mod denoise;
pub mod hash;
pub mod integrator;
pub mod material;
pub mod math;
pub mod parity;
pub mod sampling;
pub mod scene;
