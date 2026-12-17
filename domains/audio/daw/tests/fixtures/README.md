# DAW test fixtures

- `v1_project.daw` and `v1_project.master.wav`: a small v1 (`BSDAW1LE`) project and its bounced master, written by the unmodified v1 `daw::project` code at Forge commit `fb763c3c` (daw sources last changed in `bd1e542b`). `tests/song.rs` requires the current code to load it, save it byte-identically, bounce the same master, and upgrade it to v2.
- `daw_inserts.c`: source for two stereo CLAP effects (gain and one-pole low-pass). `tests/song.rs` compiles it into Linux `.so` files with the system C compiler and the staged CLAP SDK headers.
