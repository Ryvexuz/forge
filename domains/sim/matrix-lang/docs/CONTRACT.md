# Node 3.23 — Matrix language and notebook

Run the reference filter from the Forge workspace with `cargo run --offline --locked -j1 -p matrix-lang --example matrix_notebook_check`. The example saves and reloads [the input notebook](../examples/tutorial.book) and emits input and filtered spectra as SVG and raw 400 × 180 premultiplied sRGBA8 under `FORGE_SCRATCH_DIR/node323-matrix-lang`. The default root in a Broadsword checkout is `scratch/`.

## Editing and rerunning

`NotebookDocument::parse` and `load` accept UTF-8 with LF or CRLF. Each `%%` header begins a named cell with an optional plot request. `write` and `save` store ordered scripts and plot requests with LF endings. A save stages a new sibling ending in `.partial` before renaming. An existing partial file blocks the save.

```text
schema=matrix-notebook-v1
%% sample plot=y
t = linspace(0, 1, 129)
y = sin(2 * pi * 4 * t)
%% spectrum plot=mag
mag = fft_mag(y)
```

A structural edit error preserves the existing document. Every accepted `edit(cell, script)` invalidates all arrays and plots. `run()` evaluates from scratch in source order with a shared work limit. A failed cell publishes no results. On success `value(name)` returns the final variable binding. `plot(cell)` shows that cell's chosen vector at the time the cell finished. The CPU renderer in `platform/vector2d` rasterizes the same SVG returned by the API. This contract covers the matrix language and its Simulation Studio benchmark. Desktop scripting and notebook UI integration remain separate.

## The v2 dialect

A document that starts with `schema=matrix-notebook-v2` uses MATLAB-style signal-processing syntax. `write` and `save` keep that line. A v1 document behaves as before, including its packed `fft`. In code, `Notebook::with_dialect` selects the language.

[`basic_spectral_analysis.book`](../examples/basic_spectral_analysis.book) runs the statements of the noisy-signal section of MathWorks' [Basic Spectral Analysis](https://www.mathworks.com/help/matlab/math/basic-spectral-analysis.html), split into four cells.

**The noise samples differ from MATLAB's.** MATLAB does not publish how `randn` draws normal samples. Forge uses its own seeded generator (xoshiro256++ with Box-Muller). The same build repeats the same samples, and `rng('default')` restarts them. No other `rng` argument is accepted.

v2 adds:

- `%` comments, `...` continuation and single-quoted strings. Strings are only arguments of `rng`, `xlabel` and `ylabel`. Numbers may have an exponent, such as `1e-9`.
- Ranges `a:b` and `a:step:b`, with MATLAB's endpoint rounding. An empty range or a zero or wrong-direction step is an error, because empty matrices are not supported.
- `fft` of a vector returns a complex vector of the same shape. `abs`, `fftshift`, `real`, `imag`, `size` and `length` accept complex values. Every other operation refuses them with an error, including arithmetic, transpose, indexing and `ifft_real`.
- `fftshift`, `size`, `length`, `randn`, `real` and `imag`. v1 scripts can still use these names for variables.
- `plot(x, y)` with `xlabel` and `ylabel`. Each cell draws one figure, at 400 × 180, so a second plot goes in a new `%%` cell. MATLAB would draw over the first one in the same window. A cell uses either `plot=` in its header or `plot(x, y)`. Labels hold up to 23 printable ASCII characters.

Complex variables are read with `complex_value(name)` and are never returned by `value(name)`. `figure(cell)` returns a figure's data and labels. `outputs_csv` writes a complex variable `y` as `y.re` and `y.im`.

## Limits and numerical conventions

- Up to 65,536 bytes, 64 cells, 24 levels of parentheses and 131,072 named elements in total. Plots take 2–4,096 samples and the document can plot at most 8,192 samples. The evaluator budgets 64 million work units across a run, charging array lengths, dense operation sizes, FFT stages and convolution products. This is an operation budget, with no wall-clock guarantee.
- Identifiers use ASCII letters, digits and underscores, starting with a letter or underscore. The constant `pi` is reserved. Separate statements with line breaks or semicolons. A `#` starts a comment through the line ending. v2 ranges, `randn`, `fftshift` and figures obey the same element, work and plot limits, and a complex element counts twice. Dimensions and tap counts must be positive integers. Invalid shapes, nonfinite results and divisions by values of magnitude at most 1e-15 are errors.
- Dense products and the partial-pivoting single-column `solve` use `core/numerics`. A singular system reports an error. Scalar multiplication broadcasts. The reference absolute tolerance is 1e-9.
- `fft_mag` uses the numerics FFT and pads to the next power of two. Amplitudes divide by the original sample count. Only interior one-sided bins are doubled. Older scripts saw **twice the correct Nyquist amplitude**. For the bundled 1,024 Hz filter the old final bin was 0.0005315445422 and the corrected bin is 0.0002657722711.
- `conv(x,h)` uses zero extension and retains `len(x)` samples of full linear convolution starting at zero-based index `floor(len(h)/2)`. Earlier versions computed correlation. For `x = [1,2,3,4,5]` and `h = [1,-2,4,3]` the result is `[3,9,15,15,32]`. The tutorial's symmetric odd filter is unchanged to rounding error.
- `fir_lowpass` normalizes a Hamming-windowed sinc to unit DC gain. Positive tap counts round up to odd with a minimum of three. The script rejects nonpositive rates and cutoff/rate outside [0.0001, 0.49] before calling the routine. At 1,024 samples/s, the 65-tap 110 Hz reference preserves the 50 Hz line within 1.5 dB and attenuates the 220 Hz line by more than 20 dB.
