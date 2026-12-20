//! Node 3.23: Matrix language, DSP (FFT/FIR/conv), notebook REPL, and SVG plots.

pub mod config;
mod document;
pub mod dsp;
pub mod eval;
pub mod matrix;
pub mod poly;

pub use config::{ConfigError, MatrixLangConfig};
pub use document::{MAX_INPUT_NAME_BYTES, NotebookDocument, Plot, TUTORIAL};
pub use dsp::{conv1d_same, fft_magnitude, fft_real, fir_lowpass, ifft_real};
pub use eval::{BUILTINS, EvalError, Notebook, render_svg_line_plot, statements};
pub use matrix::{Index, Matrix, MatrixError};

/// Element budget of one notebook run: all variables together, including
/// inputs passed to [`NotebookDocument::run_with_inputs`].
pub const MAX_ELEMENTS: usize = 131_072;
