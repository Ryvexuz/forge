# window-input

Node `1.1` Window and Input platform crate (`groups/shell/window-input`, std-only):
- Versioned `InputEvent` and `wininput 1` log format (`events`)
- Exact `POINTER_PEN_INFO` pressure (`0..=1024`), tilt (`-90..=90`), and rotation (`0..=359`) decoders (`pen`)
- `Clock` (`FakeClock` / Win32 `QpcClock`) and `LatencyRecorder` with `p50_us`, `p99_us`, `max_us` (`latency`)
- Multi-window Win32 host (`WindowHost`) with isolated per-window queues and native `HWND`s (`win32`)

## Linux desktop windows

The loader discovers the source-built Broadsword SDL3 SDK (`release-3.4.22`,
containing `libSDL3.so.0`) automatically from the configured SDK folder
(Forge's staged native directory via `forge.toml` / `FORGE_NATIVE_ROOT`, or
`$BROADSWORD_SDK_PREFIX` / `$HOME/.local/share/broadsword-sdk`). You can also
override it explicitly by setting `FORGE_SDL3_DIR` to the absolute SDK library
directory. System `libSDL3.so.0` copies are never loaded, symlinks escaping the
SDK directory are rejected, and `SDL3_DYNAMIC_API` / `SDL_DYNAMIC_API` must be
unset. The planned winit alternative would require an explicit backend decision.
There is no automatic fallback.

Open, pump, and drop every window on the process main thread. SDL video belongs
to the first initializing thread for the rest of the process. Pump each window
to consume its own events. A process Quit is delivered to all open windows.
Direct pen filtering is per window. SDL timestamps currently use the legacy
`PointerQpc` label and cannot establish Linux pen latency.

Software presentation requires an exact pixel-size match. A compositor that
overrides the requested size causes `present_bgra` to return an error with both
sizes. Propagate it to the host, and stop software presentation once a GPU
surface has been attached.

With the SDK configured, `cargo test -p window-input` uses SDL's dummy video
driver. Run `cargo test -p window-input --test linux_live_window` separately
on a live Wayland or X11 desktop. Select the driver with `SDL_VIDEO_DRIVER`.
The X11 test requires `xdotool` on PATH and injects a key and a click.
