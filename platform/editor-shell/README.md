# editor-shell (Node 1.5)

Std-only UI framework, docking shell, mode switcher, software painter, and out-of-process C ABI plugin host for Broadsword Forge (`groups/shell/editor-shell`).

## Architecture & Layers

1. **Data (`dock`, `layout_file`, `layout_cmd`, `protocol`, `theme`):**
   Pure std-only data structures and versioned text/binary codecs. Split ratios use `1/65536` fixed-point integers with exact integer rectangle layout so saved layouts restore byte-for-byte and pixel-for-pixel.
2. **Shell logic (`mode`, `panel`, `atlas`, `paint`, `frame`):**
   Lazy mode activation, per-mode dock perspectives, in-process `catch_unwind` containment, PGM box-atlas blitting, and software RGBA framebuffer rendering at 60 fps.
3. **Services (`services`):**
   Language-neutral trait boundaries (`CoreAccess`, `TextService`, `InputSource`, `PropertySource`, `CommandSink`). Modes read and edit one shared live core atomically through `CoreAccess::apply_checked` with zero core copies on mode switches.
4. **Extension API (`plugin_abi`, `plugin`, `plugin_dll`, `bin/plugin_host`):**
   Frozen C ABI (`include/broadsword_plugin.h`) for third-party `cdylib` plugins isolated inside per-plugin `plugin_host` child processes over length-prefixed stdin/stdout pipes.
5. **Windows glue (`win32`):**
   Hand-declared Win32 window + `StretchDIBits` present used by `examples/shell_live.rs`.

## Build & Test

From the Broadsword root:

```powershell
cargo build --manifest-path projects/forge/Cargo.toml --offline --locked -p editor-shell --examples
cargo clippy --manifest-path projects/forge/Cargo.toml --offline --locked -p editor-shell --all-targets -- -D warnings
cargo test --manifest-path projects/forge/Cargo.toml --offline --locked -p editor-shell
```
