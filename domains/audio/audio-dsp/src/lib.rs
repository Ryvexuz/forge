//! Headless audio DSP engine, spectral/FFT convolution (`numerics`/`rustfft`), and CLAP-ABI plugin host.

pub mod automation;
pub mod block;
pub mod effect;
pub mod format;
pub mod graph;
pub mod midi;
pub mod pdc;
pub mod plugin;
pub mod processor;
pub mod sink;
pub mod spectral;
pub mod track;
