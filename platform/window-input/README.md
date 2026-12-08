# window-input

Node `1.1` Window and Input platform crate (`groups/shell/window-input`, std-only):
- Versioned `InputEvent` and `wininput 1` log format (`events`)
- Exact `POINTER_PEN_INFO` pressure (`0..=1024`), tilt (`-90..=90`), and rotation (`0..=359`) decoders (`pen`)
- `Clock` (`FakeClock` / Win32 `QpcClock`) and `LatencyRecorder` with `p50_us`, `p99_us`, `max_us` (`latency`)
- Multi-window Win32 host (`WindowHost`) with isolated per-window queues and native `HWND`s (`win32`)
