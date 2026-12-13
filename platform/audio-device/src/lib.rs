//! Low-latency full-duplex audio device verification, ring transport, rational latency math,
//! continuity monitoring, and evidence gating (Node 1.10, std-only).

pub mod backend;
pub mod config;
pub mod continuity;
pub mod evidence;
pub mod latency;
pub mod ring;
pub mod synthetic;
