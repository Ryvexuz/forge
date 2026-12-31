# studio-ui

The interface layer all of Studio's screens are built from. Studio code uses
only this crate; it re-exports the parts of egui it needs. [DESIGN.md](DESIGN.md) says why it is
egui and not a toolkit of our own, and what would change that.

| Part | What it gives |
|---|---|
| `theme` | Colours, spacing and text sizes for the dark and light theme |
| `fonts`, `icons` | Inter and JetBrains Mono, system fonts for other scripts, line icons drawn on whole pixels |
| `controls` | The shared controls |
| `edit` | Begin, live and commit for every change, and undo steps made from them |
| `commands` | One list of commands for menus, toolbars, the palette and shortcuts |
| `input` | Window events into egui, clipboard, input methods, files, pen |
| `output` | Textures and triangles to whatever draws them |
| `gpu_output` | Draws the interface with egui-wgpu on the application's own device, and shows 3D views in panels |
| `gpu_screens` | Real windows drawn that way, all on one shared device |
| `app` | One or more real windows, and frames only when something changes |
| `memory` | Keeps a frame's memory for the next one. Each program with a window calls it, `app` does |
| `kept` | Keeps the triangles of drawings with thousands of small shapes until something about them changes |
| `access` | Screen readers: AT-SPI on Linux, UI Automation on Windows |
| `software`, `software_screens` | A slow, exact renderer for tests and pictures. Not for the application |
| `harness` | Runs interface code without a window, through input events only |

## Use

```rust
let before = exposure;
let edit = slider(ui, "Exposure", &mut exposure, &NumberSpec::default(), 200.0).edit;
if let Some(step) = recorder.record(edit, &before, &exposure) {
    undo.push(step); // once per drag, not once per frame
}
```

Every control takes a name. Screen readers say it and tests find the control by
it. Changing a value reports `Edit`: `began` before the first change, `live` for
each new value, `committed` or `cancelled` at the end.

Take colours, sizes and spacing from `theme`, never from numbers in a screen.

The controls are buttons, check boxes, text, search, number fields, sliders,
choices, colours, the property grid, tree, table, picture grid, menus, toolbars,
the command palette, dialogs, toasts, progress, status lines, docking, the time ruler and the
curve editor. Lists take their items from a `TreeSource`, `TableSource` or
`GridSource` and only ever ask for what is in view. Sorting and searching very
long lists is spread over several frames.

## Dragging between controls

A list reports `drag_started`. The application answers with `drag::carry` and its
own values, of any type. Any control or 3D view asks `drag::over` whether
something is held over it or dropped on it. This works between windows, too. With
the keyboard, Ctrl+Shift+D picks things up, Tab goes to the target and Enter drops
them. `drag::files_over` does the same for files from a file manager.

## Panels and windows

`Dock` keeps panels in groups. Dragging a tab out of the window, Ctrl+Alt+Enter or
the tab's menu puts a panel into a window of its own, and the button there puts it
back where it was. All of it is part of the saved arrangement. Wayland does not
tell where windows are, so there the new window opens where the desktop puts it.

Further windows, full screen and always-on-top are asked for the way egui does it,
with `show_viewport_immediate` and `ViewportCommand`. Wayland does not let a
program stay on top; the runner reports that as a problem.

If the graphics device is lost, `gpu_screens` makes a new one and uploads the
interface's textures again. Set `GpuScreens::on_new_device` to rebuild your 3D
views on it; everything else keeps its state.

## A 3D view in a panel

There are two ways, both on the same device and without a copy:

- Render the view to a texture, call `GpuOutput::add_view` once, and paint the id
  it returns as an image. Call `replace_view` when the panel changes size. The
  texture must hold what the screen shows, so tone mapping comes first.
- `paint_callback(rect, callback)` draws in the interface's own pass, for light
  overlays. That pass has no depth buffer.

## Check

```
cargo test -p studio-ui
cargo run -p studio-ui --example gallery -- <folder>
cargo run --release -p studio-ui --example large_lists
cargo run -p studio-ui --example windows -- 5        # software
cargo run -p studio-ui --example windows -- 5 gpu
cargo run -p studio-ui --example windows -- 6 gpu lose  # gives the device up on the way
cargo run --release -p studio-ui --example many_windows
python3 platform/ui/tests/screen_reader.py <path to the built windows example>
```

`many_windows` measures 1 to 4 windows that draw all the time.

The gallery draws every control in both themes at 100%, 150% and 200% without a
window. Look at the pictures after changing a control. `large_lists` times a tree of
100,000 rows, a table of 1,000,000 and a grid of 100,000 pictures. `windows` opens two real windows for
the seconds you ask for.
`screen_reader.py` reads and presses their controls over AT-SPI, on a message
bus of its own.
