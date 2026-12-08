# Plugin / Module System

`foundation::plugin` provides a versioned C ABI plugin host (`PLUGIN_ABI_VERSION = 1`) and `HotPlugin`:
- Windows `LoadLibraryW` / `GetProcAddress` / `FreeLibrary` FFI (`PluginError::Unsupported` on non-Windows).
- Shadow-copy loading so the original `.dll` on disk is never locked and can be rebuilt while running.
- ABI version check before initialization (`AbiMismatch { expected, found }`).
- Live state transfer (`save_state` -> `init`) across reload; failed reloads keep the previous plugin instance live.
- Filename allow-list gate (`plugin_v1.dll`, `plugin_v2.dll`, `plugin_bad_abi.dll`) until the OS sandbox node is complete.

Tests in `tests/plugin.rs` compile real cdylib plugins with `rustc` and verify allow-list refusal, ABI mismatch refusal, live hot-reload state transfer, and rollback on failed reload.
