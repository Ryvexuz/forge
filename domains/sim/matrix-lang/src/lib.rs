//! Node 3.23: Matrix language, DSP (FFT/FIR/conv), notebook REPL, and SVG plots.

pub mod config;
mod document;
pub mod dsp;
pub mod eval;
pub mod matrix;

pub use config::{ConfigError, MatrixLangConfig};
pub use document::{NotebookDocument, Plot, TUTORIAL};
pub use dsp::{conv1d_same, fft_magnitude, fir_lowpass};
pub use eval::{EvalError, Notebook, render_svg_line_plot};
pub use matrix::{Matrix, MatrixError};

const MAX_ELEMENTS: usize = 131_072;
