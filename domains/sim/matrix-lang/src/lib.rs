//! Node 3.23: Matrix language, DSP (FFT/FIR/conv), notebook REPL, and SVG plots.

pub mod config;
pub mod dsp;
pub mod eval;
pub mod matrix;

pub use config::{ConfigError, MatrixLangConfig};
pub use dsp::{conv1d_same, fft_magnitude, fir_lowpass};
pub use eval::{render_svg_line_plot, EvalError, Notebook};
pub use matrix::{Matrix, MatrixError};
