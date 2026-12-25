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
Direct pen filtering is per window. Pen pressure, tilt, and barrel rotation
(`SDL_PEN_AXIS_ROTATION`, normalized to `0..=359` degrees) are decoded on the
window's monotonic Linux clock (`LinuxMonotonic` for valid SDL event timestamps
and `DispatchMonotonic` when a timestamp is absent or out of bounds). Gamepad
hotplug, axis motion, and button events are decoded through SDL3's gamepad
subsystem when available.

`GamepadConnected` says which gamepad came, and a new window hears of all that
are there. `gamepad::GamepadKind` turns buttons into the names that are printed
on it: `A` or `Cross`, `LB`, `L1` or `ZL`. It takes the type and the letters
from SDL. SDL says A, B, X and Y also of a gamepad it does not know, so such a
one gets names by place (`Bottom button`). One Joy-Con alone does too, because
it is held on its side. The tests attach virtual gamepads with the numbers of
real ones. None of it was tried with real hardware. Interface windows and
Windows report no gamepads.

Software presentation requires an exact pixel-size match. A compositor that
overrides the requested size causes `present_bgra` to return an error with both
sizes. Propagate it to the host, and stop software presentation once a GPU
surface has been attached.

With the SDK configured, `cargo test -p window-input` uses SDL's dummy video
driver. Run `cargo test -p window-input --test linux_live_window` separately
on a live Wayland or X11 desktop. Select the driver with `SDL_VIDEO_DRIVER`.
The X11 test requires `xdotool` on PATH and injects a key and a click.

## Interface windows

`ui_window::UiWindow` is the window for interfaces, on Linux and Windows. It can
be resized and reports the screen's scale. It takes full text entry with input
methods, reads and writes text and pictures on the clipboard, sets the pointer
shape and accepts dropped files. `Waker` ends a wait from another thread.

Its events are ordinary `InputEvent`s, so they can be logged and read back. The
new kinds (modifiers, text, composition, wheel, pinch, focus, scale, pointer
left, extra buttons, files) have their own tags; logs written before them still
read the same.

Differences between the systems:

- Windows reports dragged files only when they are dropped, not while they hover.
- Wayland does not tell where a window is and ignores requests to move it.
