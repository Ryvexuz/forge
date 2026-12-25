# studio-ui

The interface layer all of Studio's screens are built from. Studio code uses
only this crate; it re-exports the parts of egui it needs.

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
choices, colours, the property grid, tree, table, menus, toolbars, the command
palette, dialogs, toasts, progress, docking, the time ruler and the curve editor.
Lists take their rows from a `TreeSource` or `TableSource` and only ever ask for
the rows in view.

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
python3 platform/ui/tests/screen_reader.py <path to the built windows example>
```

The gallery draws every control in both themes at 100%, 150% and 200% without a
window. Look at the pictures after changing a control. `large_lists` times a tree of
100,000 rows and a table of 1,000,000. `windows` opens two real windows for
the seconds you ask for.
`screen_reader.py` reads and presses their controls over AT-SPI, on a message
bus of its own.
