//! Low-latency full-duplex audio device verification, ring transport, rational latency math,
//! continuity monitoring, and evidence gating (Node 1.10). Linux playback uses the configured SDL3 SDK.

pub mod backend;
pub mod biquad;
pub mod channel_map;
pub mod config;
pub mod continuity;
pub mod dc_blocker;
pub mod evidence;
pub mod fir_design;
pub mod latency;
pub mod level_meter;
pub mod ring;
pub mod sample_convert;
pub mod synthetic;
