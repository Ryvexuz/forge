# Vendored sources

Folders of one library, unmodified, with its licence texts. `build.rs` compiles them, and
`src/isolate.h` gives everything in them other names, so that they can be in one program with the
Luau of `mlua`.

| Library | Version | Archive (SHA-256) | Licence | From |
|---|---|---|---|---|
| Luau | 0.748 | `810b13d1480a7a2efa66fe356d7e551d2ba3548823a69a4df5a6597f2beb35e5` | MIT, Roblox Corporation; parts MIT, Lua.org, PUC-Rio | https://github.com/luau-lang/luau |

It has to be the version that `mlua` brings (`luau0-src` in `Cargo.lock`), so that a script means the
same to the checker and to the game. For a new one, replace the folders `Analysis`, `Ast`,
`Bytecode`, `Common`, `Compiler`, `Config` and `VM`, and see to it that `tests/together.rs` finds no
name that both have.
