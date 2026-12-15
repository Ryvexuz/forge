# Third-Party Notices and Supply-Chain Attributions

This document provides machine-verified third-party license notices, copyright attributions, and zero-GPL verification records for **Broadsword** and the **Forge** workspace.

> **Own-Code Licensing Status:** First-party Broadsword and Forge source code has **not** been assigned an outbound distribution license yet; see [`LICENSE.PENDING_USER_AUTH.md`](./LICENSE.PENDING_USER_AUTH.md) (Rule R1).

## Supply-Chain Zero-GPL Summary

- **Root Harness (`crates/broadsword`):** `1` workspace crate, `0` external third-party crates (pure Rust `std`-only).
- **Forge Workspace (`projects/forge`):** `63` workspace crates, `324` resolved external third-party crates (`cargo metadata --format-version 1 --offline --locked`), **0 GPL/AGPL-only crates** (dual-licensed `r-efi 7.2.0` (`MIT OR Apache-2.0 OR LGPL-2.1-or-later`) is consumed under `MIT` / `Apache-2.0`).
- **Native C/C++ Bundles (`shared/native/`):** `10` staged bundles (`0` GPL-linked libraries; dynamic unmodified LGPL only for `ffmpeg-lgpl`, `occt`, `proj-gdal`; `libx264`/`libx265`/`xvid` excluded; `libopenh264` enabled).
- **Automated Gate:** `python -I -B scripts/check_licenses.py` and `python -I -B scripts/native_deps.py verify-manifest`.

---

## 1. Forge Workspace Resolved Third-Party Rust Crates

Total resolved external crate packages from `cargo metadata --format-version 1 --offline --locked`: **324**.

Key adopted libraries include `faer` (`0.24.4`, `MIT`), `libm` (`0.2.16`, `MIT`), `wgpu` (`24.0.5`, `MIT OR Apache-2.0`), `rapier3d` (`0.36.1`, `Apache-2.0`), `parry3d` (`0.31.1`, `Apache-2.0`), `robust` (`1.2.0`, `MIT/Apache-2.0`), `meshopt` (`0.7.0`, `MIT`), `rkyv` (`0.8.18`, `MIT`), `lz4_flex` (`0.14.2`, `MIT`), `rustfft` (`6.4.1`, `MIT OR Apache-2.0`), `tree-sitter` (`0.27.2`, `MIT`), `wasmi` (`2.0.5`, `MIT OR Apache-2.0`), `exr` (`1.74.3`, `BSD-3-Clause`), `png` (`0.17.16`, `MIT OR Apache-2.0`), `rustybuzz` (`0.20.1`, `MIT`), `ttf-parser` (`0.25.1`, `MIT OR Apache-2.0`), and `openusd` / `openusd-schemas` (`0.9.0`, `MIT OR Apache-2.0`).

| Crate | Version | SPDX License | Repository / Source | Authors |
|---|---|---|---|---|
| `adler2` | `2.0.1` | `0BSD OR MIT OR Apache-2.0` | https://github.com/oyvindln/adler2 | Jonas Schievink <jonasschievink@gmail.com>, oyvindln <oyvindln@users.noreply.github.com> |
| `aho-corasick` | `1.1.5` | `Unlicense OR MIT` | https://github.com/BurntSushi/aho-corasick | Andrew Gallant <jamslam@gmail.com> |
| `allocator-api2` | `0.2.22` | `MIT OR Apache-2.0` | https://github.com/zakarumych/allocator-api2 | Zakarum <zaq.dev@icloud.com> |
| `android_system_properties` | `0.1.7` | `MIT OR Apache-2.0` | https://github.com/nical/android_system_properties | Nicolas Silva <nical@fastmail.com> |
| `approx` | `0.5.1` | `Apache-2.0` | https://github.com/brendanzab/approx | Brendan Zabarauskas <bjzaba@yahoo.com.au> |
| `arrayvec` | `0.7.9` | `MIT OR Apache-2.0` | https://github.com/bluss/arrayvec | bluss |
| `ash` | `0.38.0+1.3.281` | `MIT OR Apache-2.0` | https://github.com/ash-rs/ash | Maik Klein <maikklein@googlemail.com>, Benjamin Saunders <ben.e.saunders@gmail.com>, Marijn Suijten <marijn@traverseresearch.nl> (+0 more) |
| `autocfg` | `1.5.1` | `Apache-2.0 OR MIT` | https://github.com/cuviper/autocfg | Josh Stone <cuviper@gmail.com> |
| `base64` | `0.13.1` | `MIT/Apache-2.0` | https://github.com/marshallpierce/rust-base64 | Alice Maz <alice@alicemaz.com>, Marshall Pierce <marshall@mpierce.org> |
| `bit-set` | `0.8.0` | `Apache-2.0 OR MIT` | https://github.com/contain-rs/bit-set | Alexis Beingessner <a.beingessner@gmail.com> |
| `bit-vec` | `0.8.0` | `Apache-2.0 OR MIT` | https://github.com/contain-rs/bit-vec | Alexis Beingessner <a.beingessner@gmail.com> |
| `bit_field` | `0.10.4` | `MIT OR Apache-2.0` | https://github.com/phil-opp/rust-bit-field | Philipp Oppermann <dev@phil-opp.com> |
| `bitflags` | `1.3.2` | `MIT/Apache-2.0` | https://github.com/bitflags/bitflags | The Rust Project Developers |
| `bitflags` | `2.13.2` | `MIT OR Apache-2.0` | https://github.com/bitflags/bitflags | The Rust Project Developers |
| `block` | `0.1.6` | `MIT` | http://github.com/SSheldon/rust-block | Steven Sheldon |
| `bumpalo` | `3.20.4` | `MIT OR Apache-2.0` | https://github.com/fitzgen/bumpalo | Nick Fitzgerald <fitzgen@gmail.com> |
| `bytecheck` | `0.8.3` | `MIT` | https://github.com/rkyv/bytecheck | David Koloski <djkoloski@gmail.com> |
| `bytecheck_derive` | `0.8.3` | `MIT` | https://github.com/rkyv/bytecheck | David Koloski <djkoloski@gmail.com> |
| `bytemuck` | `1.25.2` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/bytemuck | Lokathor <zefria@gmail.com> |
| `bytemuck_derive` | `1.12.1` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/bytemuck | Lokathor <zefria@gmail.com> |
| `byteorder` | `1.5.0` | `Unlicense OR MIT` | https://github.com/BurntSushi/byteorder | Andrew Gallant <jamslam@gmail.com> |
| `byteorder-lite` | `0.1.0` | `Unlicense OR MIT` | https://github.com/image-rs/byteorder-lite | *(not specified in Cargo metadata)* |
| `bytes` | `1.12.2` | `MIT` | https://github.com/tokio-rs/bytes | Carl Lerche <me@carllerche.com>, Sean McArthur <sean@seanmonstar.com> |
| `cc` | `1.13.0` | `MIT OR Apache-2.0` | https://github.com/rust-lang/cc-rs | *(not specified in Cargo metadata)* |
| `cfg-if` | `1.0.5` | `MIT OR Apache-2.0` | https://github.com/rust-lang/cfg-if | Alex Crichton <alex@alexcrichton.com> |
| `cfg_aliases` | `0.2.2` | `MIT` | https://github.com/katharostech/cfg_aliases | Zicklag <zicklag@katharostech.com> |
| `codespan-reporting` | `0.11.1` | `Apache-2.0` | https://github.com/brendanzab/codespan | Brendan Zabarauskas <bjzaba@yahoo.com.au> |
| `constant_time_eq` | `0.6.2` | `CC0-1.0 OR MIT-0 OR Apache-2.0` | https://codeberg.org/cesarb/constant_time_eq | Cesar Eduardo Barros <cesarb@cesarb.eti.br> |
| `core-foundation` | `0.9.4` | `MIT OR Apache-2.0` | https://github.com/servo/core-foundation-rs | The Servo Project Developers |
| `core-foundation-sys` | `0.8.7` | `MIT OR Apache-2.0` | https://github.com/servo/core-foundation-rs | The Servo Project Developers |
| `core-graphics-types` | `0.1.3` | `MIT OR Apache-2.0` | https://github.com/servo/core-foundation-rs | The Servo Project Developers |
| `core_maths` | `0.1.1` | `MIT` | https://github.com/robertbastian/core_maths | Robert Bastian <me@robertbastian.dev |
| `crc32fast` | `1.5.6` | `MIT OR Apache-2.0` | https://github.com/srijs/rust-crc32fast | Sam Rijs <srijs@airpost.net>, Alex Crichton <alex@alexcrichton.com> |
| `crossbeam-deque` | `0.8.8` | `MIT OR Apache-2.0` | https://github.com/crossbeam-rs/crossbeam | *(not specified in Cargo metadata)* |
| `crossbeam-epoch` | `0.9.21` | `MIT OR Apache-2.0` | https://github.com/crossbeam-rs/crossbeam | *(not specified in Cargo metadata)* |
| `crossbeam-utils` | `0.8.23` | `MIT OR Apache-2.0` | https://github.com/crossbeam-rs/crossbeam | *(not specified in Cargo metadata)* |
| `crunchy` | `0.2.4` | `MIT` | https://github.com/eira-fransham/crunchy | Eira Fransham <jackefransham@gmail.com> |
| `defer` | `0.2.1` | `MIT/Apache-2.0` | https://github.com/andrewhickman/defer/ | Andrew Hickman <andrew.hickman1@sky.com>, Zakarum <zaq.dev@icloud.com> |
| `derive_more` | `2.1.1` | `MIT` | https://github.com/JelteF/derive_more | Jelte Fennema <github-tech@jeltef.nl> |
| `derive_more-impl` | `2.1.1` | `MIT` | https://github.com/JelteF/derive_more | Jelte Fennema <github-tech@jeltef.nl> |
| `document-features` | `0.2.12` | `MIT OR Apache-2.0` | https://github.com/slint-ui/document-features | Slint Developers <info@slint.dev> |
| `downcast-rs` | `2.0.2` | `MIT OR Apache-2.0` | https://github.com/marcianx/downcast-rs | *(not specified in Cargo metadata)* |
| `dyn-stack` | `0.13.2` | `MIT` | https://codeberg.org/sarah-quinones/dyn-stack | sarah <> |
| `dyn-stack-macros` | `0.1.3` | `MIT` | https://github.com/kitegi/dynstack/ | sarah quiñones<sarah@veganb.tw> |
| `either` | `1.19.0` | `MIT OR Apache-2.0` | https://github.com/rayon-rs/either | *(not specified in Cargo metadata)* |
| `ena` | `0.14.4` | `MIT OR Apache-2.0` | https://github.com/rust-lang/ena | Niko Matsakis <niko@alum.mit.edu> |
| `enum-as-inner` | `0.6.1` | `MIT/Apache-2.0` | https://github.com/bluejekyll/enum-as-inner | Benjamin Fry <benjaminfry@me.com> |
| `equator` | `0.2.2` | `MIT` | https://github.com/sarah-ek/equator/ | sarah <> |
| `equator` | `0.6.0` | `MIT` | https://github.com/sarah-ek/equator/ | sarah <> |
| `equator-macro` | `0.2.1` | `MIT` | https://github.com/sarah-ek/equator/ | sarah <> |
| `equator-macro` | `0.6.0` | `MIT` | https://github.com/sarah-ek/equator/ | sarah <> |
| `equivalent` | `1.0.3` | `Apache-2.0 OR MIT` | https://github.com/indexmap-rs/equivalent | *(not specified in Cargo metadata)* |
| `exr` | `1.74.3` | `BSD-3-Clause` | https://github.com/johannesvollmer/exrs | johannesvollmer <contact@johannesvollmer.com> |
| `faer` | `0.24.4` | `MIT` | https://codeberg.org/sarah-quinones/faer | sarah quiñones <sarah@veganb.tw> |
| `faer-traits` | `0.24.0` | `MIT` | https://codeberg.org/sarah-quinones/faer | sarah quiñones <sarah@veganb.tw> |
| `fdeflate` | `0.3.7` | `MIT OR Apache-2.0` | https://github.com/image-rs/fdeflate | The image-rs Developers |
| `find-msvc-tools` | `0.1.17` | `MIT OR Apache-2.0` | https://github.com/rust-lang/cc-rs | *(not specified in Cargo metadata)* |
| `flate2` | `1.1.11` | `MIT OR Apache-2.0` | https://github.com/rust-lang/flate2-rs | Alex Crichton <alex@alexcrichton.com>, Josh Triplett <josh@joshtriplett.org> |
| `float-cmp` | `0.10.0` | `MIT` | https://github.com/mikedilger/float-cmp | Mike Dilger <mike@mikedilger.com> |
| `fnv` | `1.0.7` | `Apache-2.0 / MIT` | https://github.com/servo/rust-fnv | Alex Crichton <alex@alexcrichton.com> |
| `foldhash` | `0.1.5` | `Zlib` | https://github.com/orlp/foldhash | Orson Peters <orsonpeters@gmail.com> |
| `foldhash` | `0.2.0` | `Zlib` | https://github.com/orlp/foldhash | Orson Peters <orsonpeters@gmail.com> |
| `foreign-types` | `0.5.0` | `MIT/Apache-2.0` | https://github.com/sfackler/foreign-types | Steven Fackler <sfackler@gmail.com> |
| `foreign-types-macros` | `0.2.4` | `MIT/Apache-2.0` | https://github.com/sfackler/foreign-types | Steven Fackler <sfackler@gmail.com> |
| `foreign-types-shared` | `0.3.1` | `MIT/Apache-2.0` | https://github.com/sfackler/foreign-types | Steven Fackler <sfackler@gmail.com> |
| `futures-core` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs | *(not specified in Cargo metadata)* |
| `futures-task` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs | *(not specified in Cargo metadata)* |
| `futures-util` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs | *(not specified in Cargo metadata)* |
| `gemm` | `0.19.0` | `MIT` | https://github.com/sarah-ek/gemm/ | sarah <> |
| `gemm-c32` | `0.19.0` | `MIT` | https://github.com/sarah-ek/gemm/ | sarah <> |
| `gemm-c64` | `0.19.0` | `MIT` | https://github.com/sarah-ek/gemm/ | sarah <> |
| `gemm-common` | `0.19.0` | `MIT` | https://github.com/sarah-ek/gemm/ | sarah <> |
| `gemm-f16` | `0.19.0` | `MIT` | https://github.com/sarah-ek/gemm/ | sarah <> |
| `gemm-f32` | `0.19.0` | `MIT` | https://github.com/sarah-ek/gemm/ | sarah <> |
| `gemm-f64` | `0.19.0` | `MIT` | https://github.com/sarah-ek/gemm/ | sarah <> |
| `generativity` | `1.2.1` | `MIT OR Apache-2.0` | https://github.com/CAD97/generativity | *(not specified in Cargo metadata)* |
| `getrandom` | `0.4.4` | `MIT OR Apache-2.0` | https://github.com/rust-random/getrandom | The Rand Project Developers |
| `gl_generator` | `0.14.0` | `Apache-2.0` | https://github.com/brendanzab/gl-rs/ | Brendan Zabarauskas <bjzaba@yahoo.com.au>, Corey Richardson, Arseny Kapoulkine |
| `glam` | `0.30.10` | `MIT OR Apache-2.0` | https://github.com/bitshifter/glam-rs | Cameron Hart <cameron.hart@gmail.com> |
| `glam` | `0.31.1` | `MIT OR Apache-2.0` | https://github.com/bitshifter/glam-rs | Cameron Hart <cameron.hart@gmail.com> |
| `glam` | `0.32.1` | `MIT OR Apache-2.0` | https://github.com/bitshifter/glam-rs | Cameron Hart <cameron.hart@gmail.com> |
| `glam` | `0.33.12` | `MIT OR Apache-2.0` | https://github.com/bitshifter/glam-rs | *(not specified in Cargo metadata)* |
| `glamx` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/dimforge/glamx | Sébastien Crozet <developer@crozet.re> |
| `glow` | `0.16.0` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/grovesNL/glow | Joshua Groves <josh@joshgroves.com>, Dzmitry Malyshau <kvarkus@gmail.com> |
| `gltf` | `1.4.1` | `MIT OR Apache-2.0` | https://github.com/gltf-rs/gltf | David Harvey-Macaulay <alteous@outlook.com> |
| `gltf-derive` | `1.4.1` | `MIT OR Apache-2.0` | https://github.com/gltf-rs/gltf | David Harvey-Macaulay <alteous@outlook.com> |
| `gltf-json` | `1.4.1` | `MIT OR Apache-2.0` | https://github.com/gltf-rs/gltf | David Harvey-Macaulay <alteous@outlook.com> |
| `glutin_wgl_sys` | `0.6.1` | `Apache-2.0` | https://github.com/rust-windowing/glutin | Kirill Chibisov <contact@kchibisov.com> |
| `gpu-alloc` | `0.6.2` | `MIT OR Apache-2.0` | https://github.com/zakarumych/gpu-alloc | Zakarum <roman@barykin.me> |
| `gpu-alloc-types` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/zakarumych/gpu-alloc | Zakarum <roman@barykin.me> |
| `gpu-allocator` | `0.27.0` | `MIT OR Apache-2.0` | https://github.com/Traverse-Research/gpu-allocator | Traverse Research <opensource@traverseresearch.nl> |
| `gpu-descriptor` | `0.3.2` | `MIT OR Apache-2.0` | https://github.com/zakarumych/gpu-descriptor | Zakarum <zakarumych@ya.ru> |
| `gpu-descriptor-types` | `0.2.0` | `MIT OR Apache-2.0` | https://github.com/zakarumych/gpu-descriptor | Zakarum <zakarumych@ya.ru> |
| `half` | `2.7.1` | `MIT OR Apache-2.0` | https://github.com/VoidStarKat/half-rs | Kathryn Long <squeeself@gmail.com> |
| `hash32` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/japaric/hash32 | Jorge Aparicio <jorge@japaric.io> |
| `hashbrown` | `0.15.5` | `MIT OR Apache-2.0` | https://github.com/rust-lang/hashbrown | Amanieu d'Antras <amanieu@gmail.com> |
| `hashbrown` | `0.16.1` | `MIT OR Apache-2.0` | https://github.com/rust-lang/hashbrown | Amanieu d'Antras <amanieu@gmail.com> |
| `hashbrown` | `0.17.2` | `MIT OR Apache-2.0` | https://github.com/rust-lang/hashbrown | *(not specified in Cargo metadata)* |
| `heapless` | `0.8.0` | `MIT OR Apache-2.0` | https://github.com/rust-embedded/heapless | Jorge Aparicio <jorge@japaric.io>, Per Lindgren <per.lindgren@ltu.se>, Emil Fresk <emil.fresk@gmail.com> |
| `heck` | `0.5.0` | `MIT OR Apache-2.0` | https://github.com/withoutboats/heck | *(not specified in Cargo metadata)* |
| `hermit-abi` | `0.5.3` | `MIT OR Apache-2.0` | https://github.com/hermit-os/hermit-rs | *(not specified in Cargo metadata)* |
| `hexf-parse` | `0.2.1` | `CC0-1.0` | https://github.com/lifthrasiir/hexf | Kang Seonghoon <public+rust@mearie.org> |
| `image` | `0.25.2` | `MIT OR Apache-2.0` | https://github.com/image-rs/image | The image-rs Developers |
| `indexmap` | `2.14.2` | `Apache-2.0 OR MIT` | https://github.com/indexmap-rs/indexmap | *(not specified in Cargo metadata)* |
| `inflections` | `1.1.1` | `MIT` | https://docs.rs/inflections | Caleb Meredith <calebmeredith8@gmail.com> |
| `interpol` | `0.2.1` | `MIT` | https://github.com/tanakh/interpol | Hideyuki Tanaka <tanaka.hideyuki@gmail.com> |
| `itoa` | `1.0.19` | `MIT OR Apache-2.0` | https://github.com/dtolnay/itoa | David Tolnay <dtolnay@gmail.com> |
| `jni-sys` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/jni-rs/jni-sys | Steven Fackler <sfackler@gmail.com> |
| `jni-sys` | `0.4.1` | `MIT OR Apache-2.0` | https://github.com/jni-rs/jni-sys | Steven Fackler <sfackler@gmail.com>, Robert Bragg <robert@sixbynine.org> |
| `jni-sys-macros` | `0.4.1` | `MIT OR Apache-2.0` | https://github.com/jni-rs/jni-sys | Robert Bragg <robert@sixbynine.org> |
| `jpeg-encoder` | `0.6.1` | `(MIT OR Apache-2.0) AND IJG` | https://github.com/vstroebel/jpeg-encoder | Volker Ströbel <volkerstroebel@mysurdity.de> |
| `js-sys` | `0.3.107` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/js-sys | The wasm-bindgen Developers |
| `khronos-egl` | `6.0.0` | `MIT/Apache-2.0` | https://github.com/timothee-haudebourg/khronos-egl | Timothée Haudebourg <author@haudebourg.net>, Sean Kerr <sean@metatomic.io> |
| `khronos_api` | `3.1.0` | `Apache-2.0` | https://github.com/brendanzab/gl-rs/ | Brendan Zabarauskas <bjzaba@yahoo.com.au>, Corey Richardson, Arseny Kapoulkine (+1 more) |
| `lazy_static` | `1.5.1` | `MIT OR Apache-2.0` | https://github.com/rust-lang-nursery/lazy-static.rs | Marvin Löbel <loebel.marvin@gmail.com> |
| `leb128fmt` | `0.1.0` | `MIT OR Apache-2.0` | https://github.com/bluk/leb128fmt | Bryant Luk <code@bryantluk.com> |
| `lebe` | `0.5.3` | `BSD-3-Clause` | https://github.com/johannesvollmer/lebe | johannesvollmer <contact@johannesvollmer.com> |
| `libc` | `0.2.191` | `MIT OR Apache-2.0` | https://github.com/rust-lang/libc | *(not specified in Cargo metadata)* |
| `libloading` | `0.8.9` | `ISC` | https://github.com/nagisa/rust_libloading/ | Simonas Kazlauskas <libloading@kazlauskas.me> |
| `libm` | `0.2.16` | `MIT` | https://github.com/rust-lang/compiler-builtins | Alex Crichton <alex@alexcrichton.com>, Amanieu d'Antras <amanieu@gmail.com>, Jorge Aparicio <japaricious@gmail.com> (+1 more) |
| `litrs` | `1.1.0` | `MIT OR Apache-2.0` | https://github.com/LukasKalbertodt/litrs | Lukas Kalbertodt <lukas.kalbertodt@gmail.com> |
| `lock_api` | `0.4.14` | `MIT OR Apache-2.0` | https://github.com/Amanieu/parking_lot | Amanieu d'Antras <amanieu@gmail.com> |
| `log` | `0.4.35` | `MIT OR Apache-2.0` | https://github.com/rust-lang/log | The Rust Project Developers |
| `logos` | `0.16.2` | `MIT OR Apache-2.0` | https://github.com/maciejhirsz/logos | Maciej Hirsz <hello@maciej.codes>, Jérome Eertmans (maintainer) <jeertmans@icloud.com> |
| `logos-codegen` | `0.16.2` | `MIT OR Apache-2.0` | https://github.com/maciejhirsz/logos | Maciej Hirsz <hello@maciej.codes>, Jérome Eertmans (maintainer) <jeertmans@icloud.com> |
| `logos-derive` | `0.16.2` | `MIT OR Apache-2.0` | https://github.com/maciejhirsz/logos | Maciej Hirsz <hello@maciej.codes>, Jérome Eertmans (maintainer) <jeertmans@icloud.com> |
| `lz4_flex` | `0.14.2` | `MIT` | https://github.com/pseitz/lz4_flex | Pascal Seitz <pascal.seitz@gmail.com>, Arthur Silva <arthurprs@gmail.com>, ticki <Ticki@users.noreply.github.com> |
| `malloc_buf` | `0.0.6` | `MIT` | https://github.com/SSheldon/malloc_buf | Steven Sheldon |
| `matrixmultiply` | `0.3.11` | `MIT/Apache-2.0` | https://github.com/bluss/matrixmultiply/ | bluss, R. Janis Goldschmidt |
| `memchr` | `2.8.4` | `Unlicense OR MIT` | https://github.com/BurntSushi/memchr | Andrew Gallant <jamslam@gmail.com>, bluss |
| `meshopt` | `0.7.0` | `MIT OR Apache-2.0` | https://github.com/gwihlidal/meshopt-rs | Graham Wihlidal <graham@wihlidal.ca> |
| `metal` | `0.31.0` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/metal-rs | gfx-rs developers |
| `miniz_oxide` | `0.8.9` | `MIT OR Zlib OR Apache-2.0` | https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide | Frommi <daniil.liferenko@gmail.com>, oyvindln <oyvindln@users.noreply.github.com>, Rich Geldreich richgel99@gmail.com |
| `miniz_oxide` | `0.9.1` | `MIT OR Zlib OR Apache-2.0` | https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide | Frommi <daniil.liferenko@gmail.com>, oyvindln <oyvindln@users.noreply.github.com>, Rich Geldreich richgel99@gmail.com |
| `multiversion` | `0.8.1` | `MIT OR Apache-2.0` | https://github.com/calebzulawski/multiversion | Caleb Zulawski <caleb.zulawski@gmail.com> |
| `multiversion-macros` | `0.8.1` | `MIT OR Apache-2.0` | https://github.com/calebzulawski/multiversion | Caleb Zulawski <caleb.zulawski@gmail.com> |
| `munge` | `0.4.7` | `MIT` | https://github.com/djkoloski/munge | David Koloski <djkoloski@gmail.com> |
| `munge_macro` | `0.4.7` | `MIT` | https://github.com/djkoloski/munge | David Koloski <djkoloski@gmail.com> |
| `naga` | `24.0.0` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu/tree/trunk/naga | gfx-rs developers |
| `nalgebra` | `0.35.0` | `Apache-2.0` | https://github.com/dimforge/nalgebra | Sébastien Crozet <developer@crozet.re> |
| `nalgebra-macros` | `0.3.0` | `Apache-2.0` | https://github.com/dimforge/nalgebra | Andreas Longva, Sébastien Crozet <developer@crozet.re> |
| `nano-gemm` | `0.2.2` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | *(not specified in Cargo metadata)* |
| `nano-gemm-c32` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `nano-gemm-c64` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `nano-gemm-codegen` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `nano-gemm-core` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `nano-gemm-f32` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `nano-gemm-f64` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `ndk-sys` | `0.5.0+25.2.9519653` | `MIT OR Apache-2.0` | https://github.com/rust-mobile/ndk | The Rust Windowing contributors |
| `nix` | `0.32.0` | `MIT` | https://github.com/nix-rust/nix | *(not specified in Cargo metadata)* |
| `num-bigint` | `0.4.8` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-bigint | The Rust Project Developers |
| `num-complex` | `0.4.6` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-complex | The Rust Project Developers |
| `num-derive` | `0.5.1` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-derive | The Rust Project Developers |
| `num-integer` | `0.1.47` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-integer | The Rust Project Developers |
| `num-rational` | `0.4.2` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-rational | The Rust Project Developers |
| `num-traits` | `0.2.19` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-traits | The Rust Project Developers |
| `num_cpus` | `1.17.0` | `MIT OR Apache-2.0` | https://github.com/seanmonstar/num_cpus | Sean McArthur <sean@seanmonstar.com> |
| `objc` | `0.2.7` | `MIT` | http://github.com/SSheldon/rust-objc | Steven Sheldon |
| `once_cell` | `1.21.4` | `MIT OR Apache-2.0` | https://github.com/matklad/once_cell | Aleksey Kladov <aleksey.kladov@gmail.com> |
| `openusd` | `0.9.0` | `MIT` | https://github.com/mxpv/openusd | *(not specified in Cargo metadata)* |
| `openusd-build` | `0.9.0` | `MIT` | https://github.com/mxpv/openusd | *(not specified in Cargo metadata)* |
| `openusd-schemas` | `0.9.0` | `MIT` | https://github.com/mxpv/openusd | *(not specified in Cargo metadata)* |
| `ordered-float` | `4.6.0` | `MIT` | https://github.com/reem/rust-ordered-float | Jonathan Reem <jonathan.reem@gmail.com>, Matt Brubeck <mbrubeck@limpet.net> |
| `ordered-float` | `5.5.1` | `MIT` | https://github.com/reem/rust-ordered-float | Jonathan Reem <jonathan.reem@gmail.com>, Matt Brubeck <mbrubeck@limpet.net> |
| `parking_lot` | `0.12.5` | `MIT OR Apache-2.0` | https://github.com/Amanieu/parking_lot | Amanieu d'Antras <amanieu@gmail.com> |
| `parking_lot_core` | `0.9.12` | `MIT OR Apache-2.0` | https://github.com/Amanieu/parking_lot | Amanieu d'Antras <amanieu@gmail.com> |
| `parry3d` | `0.31.1` | `Apache-2.0` | https://github.com/dimforge/parry | Sébastien Crozet <developer@crozet.re> |
| `paste` | `1.0.15` | `MIT OR Apache-2.0` | https://github.com/dtolnay/paste | David Tolnay <dtolnay@gmail.com> |
| `pin-project-lite` | `0.2.19` | `Apache-2.0 OR MIT` | https://github.com/taiki-e/pin-project-lite | *(not specified in Cargo metadata)* |
| `pkg-config` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/pkg-config-rs | Alex Crichton <alex@alexcrichton.com> |
| `png` | `0.17.16` | `MIT OR Apache-2.0` | https://github.com/image-rs/image-png | The image-rs Developers |
| `pollster` | `0.4.0` | `Apache-2.0/MIT` | https://github.com/zesterer/pollster | Joshua Barretto <joshua.s.barretto@gmail.com> |
| `presser` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/EmbarkStudios/presser | Embark <opensource@embark-studios.com>, Gray Olson <gray@grayolson.com |
| `prettyplease` | `0.3.0` | `MIT OR Apache-2.0` | https://github.com/dtolnay/prettyplease | David Tolnay <dtolnay@gmail.com> |
| `primal-check` | `0.3.4` | `MIT OR Apache-2.0` | https://github.com/huonw/primal | Huon Wilson <dbau.pp@gmail.com> |
| `private-gemm-x86` | `0.1.22` | `MIT` | https://github.com/sarah-quinones/gemm-x64-v2/ | sarah quiñones <sarah@veganb.tw> |
| `proc-macro2` | `1.0.107` | `MIT OR Apache-2.0` | https://github.com/dtolnay/proc-macro2 | David Tolnay <dtolnay@gmail.com>, Alex Crichton <alex@alexcrichton.com> |
| `profiling` | `1.0.18` | `MIT OR Apache-2.0` | https://github.com/aclysma/profiling | Philip Degarmo <aclysma@gmail.com> |
| `profiling-procmacros` | `1.0.18` | `MIT OR Apache-2.0` | https://github.com/aclysma/profiling | Philip Degarmo <aclysma@gmail.com> |
| `ptr_meta` | `0.3.2` | `MIT` | https://github.com/rkyv/ptr_meta | David Koloski <djkoloski@gmail.com> |
| `ptr_meta_derive` | `0.3.2` | `MIT` | https://github.com/rkyv/ptr_meta | David Koloski <djkoloski@gmail.com> |
| `pulp` | `0.22.3` | `MIT` | https://github.com/sarah-quinones/pulp/ | sarah quiñones <sarah@veganb.tw> |
| `pulp-wasm-simd-flag` | `0.1.1` | `MIT` | https://github.com/sarah-quinones/pulp/ | sarah quiñones <sarah@veganb.tw> |
| `qd` | `0.8.0` | `MIT` | https://github.com/sarah-quinones/qd/ | sarah <> |
| `quote` | `1.0.47` | `MIT OR Apache-2.0` | https://github.com/dtolnay/quote | David Tolnay <dtolnay@gmail.com> |
| `r-efi` | `7.2.0` | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | https://github.com/r-efi/r-efi | *(not specified in Cargo metadata)* |
| `rancor` | `0.1.3` | `MIT` | https://github.com/rkyv/rancor | David Koloski <djkoloski@gmail.com> |
| `range-alloc` | `0.1.5` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/range-alloc | the gfx-rs Developers |
| `rapier3d` | `0.36.1` | `Apache-2.0` | https://github.com/dimforge/rapier | Sébastien Crozet <sebcrozet@dimforge.com> |
| `raw-cpuid` | `11.6.0` | `MIT` | https://github.com/gz/rust-cpuid | Gerd Zellweger <mail@gerdzellweger.com> |
| `raw-window-handle` | `0.6.2` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/rust-windowing/raw-window-handle | Osspial <osspial@gmail.com> |
| `rawpointer` | `0.2.1` | `MIT/Apache-2.0` | https://github.com/bluss/rawpointer/ | bluss |
| `rayon-core` | `1.13.0` | `MIT OR Apache-2.0` | https://github.com/rayon-rs/rayon | *(not specified in Cargo metadata)* |
| `reborrow` | `0.5.5` | `MIT` | https://github.com/sarah-ek/reborrow/ | sarah <> |
| `redox_syscall` | `0.5.18` | `MIT` | https://gitlab.redox-os.org/redox-os/syscall | Jeremy Soller <jackpot51@gmail.com> |
| `regex` | `1.13.2` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex | The Rust Project Developers, Andrew Gallant <jamslam@gmail.com> |
| `regex-automata` | `0.4.19` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex | The Rust Project Developers, Andrew Gallant <jamslam@gmail.com> |
| `regex-lite` | `0.1.9` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex | The Rust Project Developers, Andrew Gallant <jamslam@gmail.com> |
| `regex-syntax` | `0.8.12` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex | The Rust Project Developers, Andrew Gallant <jamslam@gmail.com> |
| `rend` | `0.5.4` | `MIT` | https://github.com/djkoloski/rend | David Koloski <djkoloski@gmail.com> |
| `renderdoc-sys` | `1.1.0` | `MIT OR Apache-2.0` | https://github.com/ebkalderon/renderdoc-rs | Eyal Kalderon <ebkalderon@gmail.com> |
| `rkyv` | `0.8.18` | `MIT` | https://github.com/rkyv/rkyv | David Koloski <djkoloski@gmail.com> |
| `rkyv_derive` | `0.8.18` | `MIT` | https://github.com/rkyv/rkyv | David Koloski <djkoloski@gmail.com> |
| `robust` | `1.2.0` | `MIT OR Apache-2.0` | https://github.com/georust/robust | The Spade Developers, The GeoRust Developers |
| `rstar` | `0.13.1` | `MIT OR Apache-2.0` | https://github.com/georust/rstar | Stefan Altmayer <stoeoef@gmail.com>, The Georust Developers <mods@georust.org> |
| `rustc-hash` | `1.1.0` | `Apache-2.0/MIT` | https://github.com/rust-lang-nursery/rustc-hash | The Rust Project Developers |
| `rustc-hash` | `2.1.4` | `Apache-2.0 OR MIT` | https://github.com/rust-lang/rustc-hash | The Rust Project Developers |
| `rustc_version` | `0.4.1` | `MIT OR Apache-2.0` | https://github.com/djc/rustc-version-rs | *(not specified in Cargo metadata)* |
| `rustfft` | `6.4.1` | `MIT OR Apache-2.0` | https://github.com/ejmahler/RustFFT | Allen Welkie <allen.welkie at gmail>, Elliott Mahler <join.together at gmail> |
| `rustversion` | `1.0.23` | `MIT OR Apache-2.0` | https://github.com/dtolnay/rustversion | David Tolnay <dtolnay@gmail.com> |
| `rustybuzz` | `0.20.1` | `MIT` | https://github.com/harfbuzz/rustybuzz | Caleb Maclennan <caleb@alerque.com>, Laurenz Stampfl <laurenz.stampfl@gmail.com>, Yevhenii Reizner <razrfalcon@gmail.com> (+1 more) |
| `safe_arch` | `1.2.0` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/safe_arch | Lokathor <zefria@gmail.com> |
| `same-file` | `1.0.6` | `Unlicense/MIT` | https://github.com/BurntSushi/same-file | Andrew Gallant <jamslam@gmail.com> |
| `scopeguard` | `1.2.0` | `MIT OR Apache-2.0` | https://github.com/bluss/scopeguard | bluss |
| `semver` | `1.0.28` | `MIT OR Apache-2.0` | https://github.com/dtolnay/semver | David Tolnay <dtolnay@gmail.com> |
| `seq-macro` | `0.3.6` | `MIT OR Apache-2.0` | https://github.com/dtolnay/seq-macro | David Tolnay <dtolnay@gmail.com> |
| `serde` | `1.0.229` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde | Erick Tryzelaar <erick.tryzelaar@gmail.com>, David Tolnay <dtolnay@gmail.com> |
| `serde_core` | `1.0.229` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde | Erick Tryzelaar <erick.tryzelaar@gmail.com>, David Tolnay <dtolnay@gmail.com> |
| `serde_derive` | `1.0.229` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde | Erick Tryzelaar <erick.tryzelaar@gmail.com>, David Tolnay <dtolnay@gmail.com> |
| `serde_json` | `1.0.157` | `MIT OR Apache-2.0` | https://github.com/serde-rs/json | *(not specified in Cargo metadata)* |
| `shlex` | `2.0.1` | `MIT OR Apache-2.0` | https://github.com/comex/rust-shlex | comex <comexk@gmail.com>, Fenhl <fenhl@fenhl.net>, Adrian Taylor <adetaylor@chromium.org> (+3 more) |
| `simba` | `0.10.2` | `Apache-2.0` | https://github.com/dimforge/simba | sebcrozet <developer@crozet.re> |
| `simd-adler32` | `0.3.10` | `MIT` | https://github.com/mcountryman/simd-adler32 | Marvin Countryman <me@maar.vin> |
| `simdutf8` | `0.1.5` | `MIT OR Apache-2.0` | https://github.com/rusticstuff/simdutf8 | Hans Kratz <hans@appfour.com> |
| `slab` | `0.4.12` | `MIT` | https://github.com/tokio-rs/slab | Carl Lerche <me@carllerche.com> |
| `slotmap` | `1.1.1` | `Zlib` | https://github.com/orlp/slotmap | Orson Peters <orsonpeters@gmail.com> |
| `smallvec` | `1.16.6` | `MIT OR Apache-2.0` | https://github.com/smallvec/smallvec | The Servo Project Developers |
| `smawk` | `0.3.3` | `MIT` | https://github.com/mgeisler/smawk | Martin Geisler <martin@geisler.net> |
| `spade` | `2.15.1` | `MIT OR Apache-2.0` | https://github.com/Stoeoef/spade | Stefan Altmayer <stoeoef@gmail.com> |
| `spin` | `0.9.9` | `MIT` | https://github.com/mvdnes/spin-rs.git | Mathijs van de Nes <git@mathijs.vd-nes.nl>, John Ericson <git@JohnEricson.me>, Joshua Barretto <joshua.s.barretto@gmail.com> (+0 more) |
| `spirv` | `0.3.0+sdk-1.3.268.0` | `Apache-2.0` | https://github.com/gfx-rs/rspirv | Lei Zhang <antiagainst@gmail.com> |
| `stable_deref_trait` | `1.2.1` | `MIT OR Apache-2.0` | https://github.com/storyyeller/stable_deref_trait | Robert Grosse <n210241048576@gmail.com> |
| `static_assertions` | `1.1.0` | `MIT OR Apache-2.0` | https://github.com/nvzqz/static-assertions-rs | Nikolai Vazquez |
| `streaming-iterator` | `0.1.9` | `MIT OR Apache-2.0` | https://github.com/sfackler/streaming-iterator | Steven Fackler <sfackler@gmail.com> |
| `strength_reduce` | `0.2.4` | `MIT OR Apache-2.0` | http://github.com/ejmahler/strength_reduce | Elliott Mahler <join.together@gmail.com> |
| `string-interner` | `0.19.0` | `MIT/Apache-2.0` | https://github.com/robbepop/string-interner | Robbepop |
| `strum` | `0.26.3` | `MIT` | https://github.com/Peternator7/strum | Peter Glotfelty <peter.glotfelty@microsoft.com> |
| `strum` | `0.28.0` | `MIT` | https://github.com/Peternator7/strum | Peter Glotfelty <peter.glotfelty@microsoft.com> |
| `strum_macros` | `0.26.4` | `MIT` | https://github.com/Peternator7/strum | Peter Glotfelty <peter.glotfelty@microsoft.com> |
| `strum_macros` | `0.28.0` | `MIT` | https://github.com/Peternator7/strum | Peter Glotfelty <peter.glotfelty@microsoft.com> |
| `syn` | `1.0.109` | `MIT OR Apache-2.0` | https://github.com/dtolnay/syn | David Tolnay <dtolnay@gmail.com> |
| `syn` | `2.0.119` | `MIT OR Apache-2.0` | https://github.com/dtolnay/syn | David Tolnay <dtolnay@gmail.com> |
| `syn` | `3.0.10` | `MIT OR Apache-2.0` | https://github.com/dtolnay/syn | David Tolnay <dtolnay@gmail.com> |
| `sysctl` | `0.6.0` | `MIT` | https://github.com/johalun/sysctl-rs | Johannes Lundberg <johalun0@gmail.com>, Ivan Temchenko <ivan.temchenko@yandex.ua>, Fabian Freyer <fabian.freyer@physik.tu-berlin.de> (+0 more) |
| `target-features` | `0.1.6` | `MIT OR Apache-2.0` | https://github.com/calebzulawski/target-features | Caleb Zulawski <caleb.zulawski@gmail.com> |
| `termcolor` | `1.4.1` | `Unlicense OR MIT` | https://github.com/BurntSushi/termcolor | Andrew Gallant <jamslam@gmail.com> |
| `textwrap` | `0.16.4` | `MIT` | https://github.com/mgeisler/textwrap | *(not specified in Cargo metadata)* |
| `thiserror` | `1.0.69` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror | David Tolnay <dtolnay@gmail.com> |
| `thiserror` | `2.0.21` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror | David Tolnay <dtolnay@gmail.com> |
| `thiserror-impl` | `1.0.69` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror | David Tolnay <dtolnay@gmail.com> |
| `thiserror-impl` | `2.0.21` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror | David Tolnay <dtolnay@gmail.com> |
| `tinyvec` | `1.13.3` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/tinyvec | Lokathor <zefria@gmail.com> |
| `tokio` | `1.54.1` | `MIT` | https://github.com/tokio-rs/tokio | Tokio Contributors <team@tokio.rs> |
| `transpose` | `0.2.3` | `MIT OR Apache-2.0` | https://github.com/ejmahler/transpose | Elliott Mahler <join.together@gmail.com> |
| `tree-sitter` | `0.27.2` | `MIT` | https://github.com/tree-sitter/tree-sitter | Max Brunsfeld <maxbrunsfeld@gmail.com>, Amaan Qureshi <amaanq12@gmail.com> |
| `tree-sitter-json` | `0.24.8` | `MIT` | https://github.com/tree-sitter/tree-sitter-json | Max Brunsfeld <maxbrunsfeld@gmail.com>, Amaan Qureshi <amaanq12@gmail.com> |
| `tree-sitter-language` | `0.1.9` | `MIT` | https://github.com/tree-sitter/tree-sitter | Max Brunsfeld <maxbrunsfeld@gmail.com>, Amaan Qureshi <amaanq12@gmail.com> |
| `tree-sitter-python` | `0.25.0` | `MIT` | https://github.com/tree-sitter/tree-sitter-python | Max Brunsfeld <maxbrunsfeld@gmail.com>, Amaan Qureshi <amaanq12@gmail.com> |
| `tree-sitter-rust` | `0.24.2` | `MIT` | https://github.com/tree-sitter/tree-sitter-rust | Max Brunsfeld <maxbrunsfeld@gmail.com>, Amaan Qureshi <amaanq12@gmail.com> |
| `ttf-parser` | `0.25.1` | `MIT OR Apache-2.0` | https://github.com/harfbuzz/ttf-parser | Caleb Maclennan <caleb@alerque.com>, Laurenz Stampfl <laurenz.stampfl@gmail.com>, Yevhenii Reizner <razrfalcon@gmail.com> (+1 more) |
| `twox-hash` | `2.1.5` | `MIT` | https://github.com/shepmaster/twox-hash | Jake Goulding <jake.goulding@gmail.com> |
| `typed-path` | `0.13.0` | `MIT OR Apache-2.0` | https://github.com/chipsenkbeil/typed-path | Chip Senkbeil <chip@senkbeil.org> |
| `typenum` | `1.20.1` | `MIT OR Apache-2.0` | https://github.com/paholg/typenum | *(not specified in Cargo metadata)* |
| `unicode-bidi` | `0.3.18` | `MIT OR Apache-2.0` | https://github.com/servo/unicode-bidi | The Servo Project Developers |
| `unicode-bidi-mirroring` | `0.4.0` | `MIT/Apache-2.0` | https://github.com/RazrFalcon/unicode-bidi-mirroring | Yevhenii Reizner <razrfalcon@gmail.com> |
| `unicode-ccc` | `0.4.0` | `MIT/Apache-2.0` | https://github.com/RazrFalcon/unicode-ccc | Yevhenii Reizner <razrfalcon@gmail.com> |
| `unicode-ident` | `1.0.27` | `(MIT OR Apache-2.0) AND Unicode-3.0` | https://github.com/dtolnay/unicode-ident | David Tolnay <dtolnay@gmail.com> |
| `unicode-properties` | `0.1.5` | `(MIT OR Apache-2.0) AND Unicode-3.0` | https://github.com/unicode-rs/unicode-properties | Charles Lew <crlf0710@gmail.com>, Manish Goregaokar <manishsmail@gmail.com> |
| `unicode-script` | `0.5.9` | `MIT OR Apache-2.0` | https://github.com/unicode-rs/unicode-script | Manish Goregaokar <manishsmail@gmail.com> |
| `unicode-width` | `0.1.14` | `MIT OR Apache-2.0` | https://github.com/unicode-rs/unicode-width | kwantam <kwantam@gmail.com>, Manish Goregaokar <manishsmail@gmail.com> |
| `unicode-width` | `0.2.3` | `MIT OR Apache-2.0` | https://github.com/unicode-rs/unicode-width | kwantam <kwantam@gmail.com>, Manish Goregaokar <manishsmail@gmail.com> |
| `unicode-xid` | `0.2.6` | `MIT OR Apache-2.0` | https://github.com/unicode-rs/unicode-xid | erick.tryzelaar <erick.tryzelaar@gmail.com>, kwantam <kwantam@gmail.com>, Manish Goregaokar <manishsmail@gmail.com> |
| `urlencoding` | `2.1.3` | `MIT` | https://github.com/kornelski/rust_urlencoding | Kornel <kornel@geekhood.net>, Bertram Truong <b@bertramtruong.com> |
| `uuid` | `1.29.3` | `Apache-2.0 OR MIT` | https://github.com/uuid-rs/uuid | *(not specified in Cargo metadata)* |
| `version_check` | `0.9.5` | `MIT/Apache-2.0` | https://github.com/SergioBenitez/version_check | Sergio Benitez <sb@sergio.bz> |
| `walkdir` | `2.5.1` | `Unlicense/MIT` | https://github.com/BurntSushi/walkdir | Andrew Gallant <jamslam@gmail.com> |
| `wasm-bindgen` | `0.2.130` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen | The wasm-bindgen Developers |
| `wasm-bindgen-futures` | `0.4.80` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/futures | The wasm-bindgen Developers |
| `wasm-bindgen-macro` | `0.2.130` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/macro | The wasm-bindgen Developers |
| `wasm-bindgen-macro-support` | `0.2.130` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/main/crates/macro-support | The wasm-bindgen Developers |
| `wasm-bindgen-shared` | `0.2.130` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/shared | The wasm-bindgen Developers |
| `wasm-encoder` | `0.262.0` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasm-tools/tree/main/crates/wasm-encoder | Nick Fitzgerald <fitzgen@gmail.com> |
| `wasmi` | `2.0.5` | `MIT/Apache-2.0` | https://github.com/wasmi-labs/wasmi | Robin Freyler <robin.freyler@gmail.com> |
| `wasmi_collections` | `2.0.5` | `MIT/Apache-2.0` | https://github.com/wasmi-labs/wasmi | Robin Freyler <robin.freyler@gmail.com> |
| `wasmi_core` | `2.0.5` | `MIT/Apache-2.0` | https://github.com/wasmi-labs/wasmi | Robin Freyler <robin.freyler@gmail.com> |
| `wasmi_ir` | `2.0.5` | `MIT/Apache-2.0` | https://github.com/wasmi-labs/wasmi | Robin Freyler <robin.freyler@gmail.com> |
| `wasmparser` | `0.228.0` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasm-tools/tree/main/crates/wasmparser | Yury Delendik <ydelendik@mozilla.com> |
| `wasmparser` | `0.262.0` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasm-tools/tree/main/crates/wasmparser | Yury Delendik <ydelendik@mozilla.com> |
| `web-sys` | `0.3.107` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/web-sys | The wasm-bindgen Developers |
| `wgpu` | `24.0.5` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wgpu-core` | `24.0.5` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wgpu-hal` | `24.0.4` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wgpu-types` | `24.0.0` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wide` | `1.7.1` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/wide | Lokathor <zefria@gmail.com> |
| `winapi-util` | `0.1.11` | `Unlicense OR MIT` | https://github.com/BurntSushi/winapi-util | Andrew Gallant <jamslam@gmail.com> |
| `windows` | `0.58.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows-core` | `0.58.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows-implement` | `0.58.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows-interface` | `0.58.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows-link` | `0.2.1` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | *(not specified in Cargo metadata)* |
| `windows-result` | `0.2.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows-strings` | `0.1.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows-sys` | `0.61.2` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | *(not specified in Cargo metadata)* |
| `windows-targets` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_aarch64_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_aarch64_msvc` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_i686_gnu` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_i686_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_i686_msvc` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_x86_64_gnu` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_x86_64_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_x86_64_msvc` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `xml-rs` | `0.8.29` | `MIT` | https://github.com/kornelski/xml-rs | Vladimir Matveev <vmatveev@citrine.cc> |
| `zerocopy` | `0.8.66` | `BSD-2-Clause OR Apache-2.0 OR MIT` | https://github.com/google/zerocopy | *(not specified in Cargo metadata)* |
| `zerocopy-derive` | `0.8.66` | `BSD-2-Clause OR Apache-2.0 OR MIT` | https://github.com/google/zerocopy | *(not specified in Cargo metadata)* |
| `zeroize` | `1.9.2` | `Apache-2.0 OR MIT` | https://github.com/RustCrypto/utils | The RustCrypto Project Developers |
| `zeroize_derive` | `1.5.0` | `Apache-2.0 OR MIT` | https://github.com/RustCrypto/utils | The RustCrypto Project Developers |
| `zip` | `9.9.0` | `MIT` | https://github.com/zip-rs/zip2 | Mathijs van de Nes <git@mathijs.vd-nes.nl>, Marli Frost <marli@frost.red>, Ryan Levick <ryan.levick@gmail.com> (+1 more) |
| `zlib-rs` | `0.6.9` | `Zlib` | https://github.com/trifectatechfoundation/zlib-rs | *(not specified in Cargo metadata)* |
| `zmij` | `1.0.23` | `MIT` | https://github.com/dtolnay/zmij | David Tolnay <dtolnay@gmail.com> |
| `zopfli` | `0.8.4` | `Apache-2.0` | https://github.com/zopfli-rs/zopfli | *(not specified in Cargo metadata)* |
| `zune-core` | `0.4.12` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/etemesi254/zune-image/tree/dev/zune-core | *(not specified in Cargo metadata)* |
| `zune-inflate` | `0.2.54` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/etemesi254/zune-image/tree/main/zune-inflate | *(not specified in Cargo metadata)* |
| `zune-jpeg` | `0.4.21` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/etemesi254/zune-image/tree/dev/crates/zune-jpeg | caleb <etemesicaleb@gmail.com> |

---

## 2. Native C/C++ SDK & Runtime Dependencies (`shared/native/`)

All native C/C++ dependencies follow ADR 0003 Option B2 / ADR 0005 (**zero GPL linkage**: permissive static/header/dynamic or unmodified dynamic LGPL only; license files staged in `shared/native/`).

### System runtime libraries (Linux, dlopen)

Forge opens the system soname `libSDL3.so.0` through `foundation::dynlib` for Linux windows. SDL 3.4.2 is [Zlib licensed](https://github.com/libsdl-org/SDL/blob/release-3.4.2/LICENSE.txt), © 1997–2026 Sam Lantinga and contributors. The system libraries are supplied separately by the OS. They add no Rust crates or staged SDK bundles. All LGPL libraries below are dynamically loaded, unmodified distribution binaries.

The Ubuntu 26.04 amd64 audit used `libsdl3-0` version `3.4.2+ds-1ubuntu1`. The archive SHA-256 matched the Ubuntu package index (`9cffe342d34a7787e25ddb28d6244158a4b44f977a2ab29bc6f4526a29e11825`). The extracted `libSDL3.so.0.4.2` SHA-256 was `6c68aecb2057c78c02cb694edc691a81f92bda2b186e6e8ad156d79638c19048`.

The table groups `readelf -d` direct dependencies, the remaining `ldd` closure and additions observed with `LD_DEBUG=files` and `/proc/self/maps` during `SDL_Init(SDL_INIT_VIDEO)`. Names omit ABI suffixes. License choices refer to the library code in the Ubuntu packages’ `/usr/share/doc/<package>/copyright` files.

| Load path | Libraries | License or selected alternative |
|---|---|---|
| Direct | libc, libm | LGPL-2.1-or-later (glibc) |
| Direct | libasound, libpulse, libfribidi | LGPL-2.1-or-later |
| Direct | libX11, libXext, libXcursor, libXi, libXfixes, libXrandr, libXss, libXtst | MIT/X11 |
| Direct | libdrm, libgbm, libwayland-egl, libwayland-cursor, libwayland-client, libxkbcommon, libdecor-0 | MIT family |
| Transitive | ld-linux-x86-64, libmvec, libpulsecommon, libsndfile, libsystemd, libasyncns, libapparmor | LGPL-2.1-or-later |
| Transitive | libmpg123, libmp3lame | LGPL-2.1, LGPL-2.0-or-later respectively |
| Transitive | libxcb, libXrender, libXau, libXdmcp, libX11-xcb, libexpat, libffi | MIT/X11 |
| Transitive | libdbus-1 | AFL-2.1 alternative, with permissive components |
| Transitive | libFLAC, libvorbis, libvorbisenc, libopus, libogg | BSD-3-Clause, with permissive components |
| Transitive | libgcc_s | GPL-3.0-or-later WITH GCC-exception-3.1 |
| Wayland decorations | libdecor-gtk, libXRes, libXcomposite, libXdamage, libXinerama, libxcb-render, libxcb-shm, libepoxy, libpixman-1, libharfbuzz, libfontconfig, liblcms2, libbrotlicommon, libbrotlidec | MIT/X11 family |
| Wayland decorations | libgtk-3, libgdk-3, libgdk_pixbuf-2.0, libglib-2.0, libgobject-2.0, libgio-2.0, libgmodule-2.0, libpango-1.0, libpangocairo-1.0, libpangoft2-1.0, libmount, libblkid, libdatrie, libthai | LGPL-2.1-or-later, including LGPL-2.0-or-later and permissive components |
| Wayland decorations | libatk-1.0, libatk-bridge-2.0, libatspi, libdconfsettings, libgvfscommon, libgvfsdbus | LGPL-2.0-or-later family |
| Wayland decorations | libseccomp, libcairo, libcairo-gobject | LGPL-2.1 (Cairo also offers MPL-1.1) |
| Wayland decorations | libglycin-2, libgraphite2, libfreetype | MPL-2.0, MPL-1.1, FreeType License respectively |
| Wayland decorations | libpcre2-8, libpng16, libbz2, libz, libselinux | BSD-3-Clause with PCRE2 exception, libpng, bzip2, Zlib, public domain respectively |
| Wayland decorations | libatomic | GPL-3.0-or-later WITH GCC-exception-3.1 |

Both dummy and GNOME Wayland video initialization succeeded. Neither trace showed a GPL-only library. The two GCC system runtimes above carry the [GCC Runtime Library Exception](https://github.com/gcc-mirror/gcc/blob/master/COPYING.RUNTIME). The dummy driver added no libraries after SDL loaded. Wayland loaded the libdecor GTK plugin and GIO modules. Other distributions, plugins and drivers can change this set.

SDL's `.note.dlopen` metadata (`readelf -n`, 18 feature records) lists libX11-xcb, libdbus-1 and libthai, which also appear in the table above. The remaining entries cover libudev.so.0/1 (LGPL-2.1-or-later), libpipewire-0.3 and liburing-ffi (MIT), libsndio (ISC), libvulkan (Apache-2.0), libEGL, libGL, libOpenGL, libGLES_CM, libGLESv1_CM and libGLESv2 (typically MIT dispatch libraries, driver-dependent). The Steam storage entry names proprietary libsteam_api. Separate binary strings also name the optional tray libraries libappindicator3 and libayatana-appindicator3 (LGPL interfaces with package-specific terms). Neither trace showed the Steam, tray or other optional libraries outside the table. The audit covers video initialization only. It does not qualify optional subsystems or vendor drivers.

### Top-Level Native Bundles (10 Packages)

| Bundle ID | Version | SPDX License | Linkage | Staged Path | SHA-256 (or Component Bundle Digest) | License Files |
|---|---|---|---|---|---|---|
| `ffmpeg-lgpl` | `9.1-15-gf808c539ae` | `LGPL-3.0-or-later` | `dynamic-lgpl` | `shared/native/ffmpeg-lgpl-9.1` | `72de42f51f1010389e26b61e3691c322a8c04350065fabe1e8a26496e114c95d` | `LICENSE.txt` |
| `clap` | `1.2.11` | `MIT` | `header-only` | `shared/native/clap-1.2.11` | `3dd17eb9f85b6746a848ffb1876ca69d1895a7cdf7a701ab3bf9a516acd8aa65` | `LICENSE` |
| `lldb-dap` | `23.1.7-llvm-mingw-20261202` | `Apache-2.0-with-LLVM-exception` | `tool-process` | `shared/native/lldb-dap-23.1.7` | `89853ceeae5863c9e69b13576d0da910b586aff5b250a3a4c2951cd71b497158` | `LICENSE.TXT` |
| `opencolorio` | `2.6.0-3-clang64` | `BSD-3-Clause` | `dynamic-permissive` | `shared/native/opencolorio-2.6.0` | `6e36eb6048d687180dbcd58a7010777969abb1cd7c55b3affdcf6cc1b805d7b8 (12 components)` | `clang64/share/licenses/opencolorio/LICENSE`, `clang64/share/licenses/expat/COPYING`, `clang64/share/licenses/imath/LICENSE.md`, `clang64/share/licenses/yaml-cpp/LICENSE`, `clang64/share/licenses/minizip-ng/LICENSE`, `clang64/share/licenses/zlib/LICENSE`, `clang64/share/licenses/bzip2/LICENSE`, `clang64/share/licenses/xz/COPYING.0BSD`, `clang64/share/licenses/zstd/LICENSE`, `clang64/share/licenses/openssl/LICENSE`, `clang64/share/licenses/libc++-runtime/LICENSE`, `clang64/share/licenses/libunwind/LICENSE` |
| `occt` | `8.0.2-novtk` | `LGPL-2.1-only` | `dynamic-lgpl` | `shared/native/occt-8.0.2` | `9163485953f8b3b0ae98361f49821f0f648187bc8a202d1f5232c4a35cf68430 (19 components)` | `Library/share/doc/opencascade/LICENSE_LGPL_21.txt`, `Library/share/doc/opencascade/OCCT_LGPL_EXCEPTION.txt`, `licenses/freeimage/license-fi.txt`, `licenses/freetype/docs/FTL.TXT`, `licenses/libraw/libraw/LICENSE.LGPL`, `licenses/liblzma/COPYING.0BSD` |
| `proj-gdal` | `9.9.0-3.13.3` | `LGPL-2.1-only` | `dynamic-lgpl` | `shared/native/proj-gdal-3.13.3` | `9d728352761dc235e45ad08f4943b625ebd33802d12062169a0e78b8e090d5a6 (37 components)` | `Library/share/doc/proj/COPYING`, `Library/share/gdal/LICENSE.TXT`, `licenses/geos/COPYING`, `licenses/libiconv/COPYING.LIB`, `licenses/liblzma/COPYING.0BSD` |
| `openusd-fixtures` | `Kitchen_set` | `TOST-1.0` | `header-only` | `shared/native/openusd-fixtures` | `5ebb2de6bce973af9ab96da362ad2e7732337062acf3a4b8e782d076aec1625f` | `LICENSE.txt` |
| `openusd-native` | `26.08-py313` | `TOST-1.0 AND Apache-2.0 AND MIT AND BSD-2-Clause AND BSD-3-Clause AND JSON AND BSL-1.0` | `dynamic-permissive` | `shared/native/openusd-26.08` | `72ba0c0f2999cb8a09cfd9990dd837e1126db84e985e8be51b2ed07616d9cea9 (8 components)` | `licenses/openusd/LICENSE.txt`, `licenses/tbb/LICENSE.txt`, `licenses/tbb/third-party-programs.txt`, `licenses/tbb-devel/LICENSE.txt`, `licenses/libmaterialx/LICENSE.txt`, `licenses/libmaterialx/THIRD-PARTY.md`, `info/licenses/LICENSE.txt`, `licenses/libhwloc/COPYING`, `licenses/python/LICENSE`, `licenses/libzlib/LICENSE` |
| `oidn` | `2.5.1` | `Apache-2.0` | `dynamic-permissive` | `shared/native/oidn-2.5.1` | `f11f91bc072a5e3a564515724cb72ab8fcfbc445c84a84c197ff9b16cc01396f` | `doc/LICENSE.txt`, `doc/third-party-programs.txt` |
| `embree` | `4.5.0` | `Apache-2.0` | `dynamic-permissive` | `shared/native/embree-4.5.0` | `06771c1463008e2fac2c9ae165902de302946f70b1b0fd21f91c55a4c88683f6` | `share/doc/Embree_superbuild/LICENSE.txt`, `share/doc/Embree_superbuild/third-party-programs.txt`, `share/doc/Embree_superbuild/third-party-programs-TBB.txt` |

### FFmpeg Zero-GPL Codec Verification (`ffmpeg-lgpl`)

- **Verified binary:** `shared/native/ffmpeg-lgpl-9.1/bin/ffmpeg.exe` (`ffmpeg version n9.1-15-gf808c539ae-20261208`)
- **Confirmed flags:** `--enable-version3 --enable-shared --disable-static --enable-libopenh264 --disable-libx264 --disable-libx265 --disable-libxavs2 --disable-libxvid` (zero `--enable-gpl`)
- **Codec policy:** GPL encoders (`libx264`, `libx265`, `libxavs2`, `libxvid`) are explicitly excluded; H.264 uses LGPL/BSD `libopenh264` dynamically.

### Native Bundle Subcomponents

| Parent Bundle | Component ID | Version | SPDX License | Linkage | SHA-256 |
|---|---|---|---|---|---|
| `opencolorio` | `opencolorio` | `2.6.0-3` | `BSD-3-Clause` | `dynamic-permissive` | `8b10a5a75a55698806d79a896319b69da0c0613a7f7d2661ad95b474fe5ab03f` |
| `opencolorio` | `expat` | `2.11.0-1` | `MIT` | `dynamic-permissive` | `38c999cf1512d5b32cbb95943d2a537e7c180ec2d3a29e8e7f69e868e1fd709c` |
| `opencolorio` | `imath` | `3.2.3-3` | `BSD-3-Clause` | `dynamic-permissive` | `116f6fedcbc02366d865201200890ee9f7d3a6ade1427be218bfc88a19c50b16` |
| `opencolorio` | `yaml-cpp` | `0.9.0-1` | `MIT` | `dynamic-permissive` | `b25eab012a0eeab26d5f9406ec94cad510980ccd1e052cd4ebbf13d251ba6cff` |
| `opencolorio` | `minizip-ng` | `4.2.2-2` | `Zlib` | `dynamic-permissive` | `9fd22ee9f5ad4dc495cde74ec0c2597d7401d214a5b173c74630d7bfb714bd5d` |
| `opencolorio` | `zlib` | `1.4-2` | `Zlib` | `dynamic-permissive` | `346b9f1fec4339ed3a7ca0280de060bdfe8e52294193331c40629ca741a9b109` |
| `opencolorio` | `bzip2` | `1.0.8-4` | `bzip2-1.0.6` | `dynamic-permissive` | `bee14f4d52c1d58b59a17eb8953f1f4361689798d15709966a3d35ef7ce52dcf` |
| `opencolorio` | `xz` | `5.8.5-1` | `0BSD` | `dynamic-permissive` | `0003479a7aae2f2fb96b552eed266a0c68fa535af4594ccc82ea2f7f380b3f83` |
| `opencolorio` | `zstd` | `1.6.0-1` | `BSD-3-Clause` | `dynamic-permissive` | `2b277df2602e6e862800c261b0bc7fd479b00cc51e20bb2123191536ab10605e` |
| `opencolorio` | `openssl` | `4.1.1-2` | `Apache-2.0` | `dynamic-permissive` | `fda337a4615730068922776c5cddd27d4adf2ccea36083bb631b4927b138b31b` |
| `opencolorio` | `libcxx-runtime` | `23.1.7-1` | `Apache-2.0-with-LLVM-exception` | `dynamic-permissive` | `2c4a7c2bba695aa553cc62956feabec69f969a662eba80ec56166c3eaf6474d0` |
| `opencolorio` | `libunwind` | `23.1.7-1` | `Apache-2.0-with-LLVM-exception` | `dynamic-permissive` | `cc0386bd38f93baeca66e116efc8700364db7b80c5581646025e1479a0d4ab00` |
| `occt` | `freeimage` | `3.18.0` | `FIPL-1.0` | `dynamic-permissive` | `532b2ee17e2ccff72e8f7a7c6e608ab6a4dd2b61626dbbe0dc2987687e5557bc` |
| `occt` | `freetype` | `2.15.0` | `FTL` | `dynamic-permissive` | `6f07e25f826794707158bdcdd00a9aa846e37378211ed5154a3cca2607611238` |
| `occt` | `imath` | `3.2.3` | `BSD-3-Clause` | `dynamic-permissive` | `0f1adaeaa4a9e0137fc61340f2d8389b87060a877d1c18186f1410ffb9f2fa92` |
| `occt` | `lcms2` | `2.20` | `MIT` | `dynamic-permissive` | `7389c5b7fafa0ff27466df34fdadb70c726ad4377f0d97aed8edbc7d0a948155` |
| `occt` | `lerc` | `4.3.0` | `Apache-2.0` | `dynamic-permissive` | `e96230bcb2e65df55c14c52ef2cbd5b688482fbb8760de59688879edcdfa3679` |
| `occt` | `libdeflate` | `1.27` | `MIT` | `dynamic-permissive` | `818c63ac4d871eacfbe36db93d65e1cc6a9f2faff2f020c15965918a799aa01d` |
| `occt` | `libfreetype6` | `2.15.0` | `FTL` | `dynamic-permissive` | `8fd2dde1988dd33ad0ada05c0236c6f8bd6899744ce5051b57def61eb79efba2` |
| `occt` | `libjpeg-turbo` | `3.2.1` | `IJG AND BSD-3-Clause AND Zlib` | `dynamic-permissive` | `195be7b2ff1eeff02b31cf366437a38d84560c2f6c4facd56b2969024f50957f` |
| `occt` | `liblzma` | `5.8.5` | `0BSD` | `dynamic-permissive` | `c8704a72b5f515d1d952fcc0b9ded8c1b525b67443dd3968c7b382aecede0345` |
| `occt` | `libpng` | `1.6.59` | `zlib-acknowledgement` | `dynamic-permissive` | `36050852deae6edc98d7b71489b8d07254e2753c69bd524bf5784927cd1f0b2c` |
| `occt` | `libraw` | `0.22.3` | `LGPL-2.1-only` | `dynamic-lgpl` | `714fe0773e45283575b3d3ccee67a0d3a3e792950e78da22503a84a3e9fb76aa` |
| `occt` | `libtiff` | `4.7.2` | `HPND` | `dynamic-permissive` | `fc42f52a57c2c246d75fe0f749bc65a90977e1cf110ff817fdd281bb0e314fbd` |
| `occt` | `libwebp-base` | `1.6.0` | `BSD-3-Clause` | `dynamic-permissive` | `4470d98d3178b0d45492eed4808afe421d2e7808352b8d06c2dc29166b75d94d` |
| `occt` | `libzlib` | `1.3.2` | `Zlib` | `dynamic-permissive` | `49fabae8c6e54e79121eebd0e627f564c6680ae7b7c8bf8c49a604f3002a8a42` |
| `occt` | `occt` | `8.0.2` | `LGPL-2.1-only` | `dynamic-lgpl` | `376e3ac3503d282c097d607aee4c0c16e9513901e350104c5bdfc25c6daaaf5b` |
| `occt` | `openexr` | `3.5.5` | `BSD-3-Clause` | `dynamic-permissive` | `f140f58a8ed15db08499da7370e590879b45774bcf0ef7d8b52b1800f893f961` |
| `occt` | `openjpeg` | `2.5.4` | `BSD-2-Clause` | `dynamic-permissive` | `d1c630ccd9ae0898b48d84e986f4c330f66a25e535f99efe8cbf03f042b33da5` |
| `occt` | `openjph` | `0.33.0` | `BSD-2-Clause` | `dynamic-permissive` | `0df9d040a87995d644a08761306cfc28298b9e4ae78ef6c42bca982915fe5581` |
| `occt` | `zstd` | `1.6.0` | `BSD-3-Clause` | `dynamic-permissive` | `695ba7625e42c1daf7d8bc1182ffa323c3792c56bda054bf29a2a4536b40b039` |
| `proj-gdal` | `blosc` | `1.21.7` | `BSD-3-Clause` | `dynamic-permissive` | `cf8e9411fa000f056e4e18f01fa82fd3e45fca157240b6a7da1dbceb950312b7` |
| `proj-gdal` | `bzip2` | `1.0.8` | `bzip2-1.0.6` | `dynamic-permissive` | `04767466ee9227c9c57ab2c6503e0149177d34111c7418d2f420297acb1eb229` |
| `proj-gdal` | `freexl` | `2.0.0` | `MPL-1.1` | `dynamic-permissive` | `32cb8a3f4c818bccf88bd82f1959f4a62f700234a0639009fc24b81aa5201b25` |
| `proj-gdal` | `geos` | `3.15.1` | `LGPL-2.1-only` | `dynamic-lgpl` | `fc28a4209882a254a8892dce1b4ac2d51bcfa2a02a21d7cf8c3d4fe00d75122b` |
| `proj-gdal` | `icu` | `79.1` | `MIT` | `dynamic-permissive` | `f5ffc5548ff51e7fb8949eca909b919ff465401f8d8a79f5fec1d11f9d27b832` |
| `proj-gdal` | `lerc` | `4.3.0` | `Apache-2.0` | `dynamic-permissive` | `e96230bcb2e65df55c14c52ef2cbd5b688482fbb8760de59688879edcdfa3679` |
| `proj-gdal` | `libarchive` | `3.8.11` | `BSD-2-Clause` | `dynamic-permissive` | `f8714cc43b80056ae9085fd1d6346f66c99875ccdae06fc82f9381b78e835313` |
| `proj-gdal` | `libbrotlicommon` | `1.2.1` | `MIT` | `dynamic-permissive` | `ed187235399123ab072168af25ecf8be23f6d1e513a007c35b8bd2942d12eb8d` |
| `proj-gdal` | `libbrotlidec` | `1.2.1` | `MIT` | `dynamic-permissive` | `55a5c6ed5b70f92abee4761462b79179ddfd8aed79594bcc7dfd1e7eb6db6be3` |
| `proj-gdal` | `libbrotlienc` | `1.2.1` | `MIT` | `dynamic-permissive` | `09fb371c65cea8a0b81870dd08d012b5280ce85ef614293641dd0c748897bdc1` |
| `proj-gdal` | `libcurl` | `8.23.0` | `curl` | `dynamic-permissive` | `060150a24accc4cb13d9b8b7ae051c844eb05c6cc247616913234c27a93b8f19` |
| `proj-gdal` | `libdeflate` | `1.27` | `MIT` | `dynamic-permissive` | `818c63ac4d871eacfbe36db93d65e1cc6a9f2faff2f020c15965918a799aa01d` |
| `proj-gdal` | `libexpat` | `2.11.0` | `MIT` | `dynamic-permissive` | `3821f2020adeeb3f9f43d25a160f97f062b75406cc66e651af62620eaeccd53b` |
| `proj-gdal` | `libgdal-core` | `3.13.3` | `MIT` | `dynamic-permissive` | `88fdb19c248a5b5bd1319a3274aee8fe3e70e3df49b578afb455ca729c2be51c` |
| `proj-gdal` | `libhwy` | `1.4.0` | `Apache-2.0 OR BSD-3-Clause` | `dynamic-permissive` | `1025cfd41fde07c7b99020ac0e177bf20b2b95c9268b0d27a6b016677333ec36` |
| `proj-gdal` | `libiconv` | `1.18` | `LGPL-2.1-only` | `dynamic-lgpl` | `35e04e3ddac7720fc7c550a1c9f998604299d6a7bd1f3ec9b2825d825061daa2` |
| `proj-gdal` | `libjpeg-turbo` | `3.2.1` | `IJG AND BSD-3-Clause AND Zlib` | `dynamic-permissive` | `195be7b2ff1eeff02b31cf366437a38d84560c2f6c4facd56b2969024f50957f` |
| `proj-gdal` | `libjxl` | `0.13.0` | `BSD-3-Clause` | `dynamic-permissive` | `70ab2aa13da58f8071708b8c277066f7f11cb23c7478e0a9846e140176bdfc20` |
| `proj-gdal` | `liblzma` | `5.8.5` | `0BSD` | `dynamic-permissive` | `c8704a72b5f515d1d952fcc0b9ded8c1b525b67443dd3968c7b382aecede0345` |
| `proj-gdal` | `libpng` | `1.6.59` | `zlib-acknowledgement` | `dynamic-permissive` | `36050852deae6edc98d7b71489b8d07254e2753c69bd524bf5784927cd1f0b2c` |
| `proj-gdal` | `libpsl` | `0.23.1` | `MIT` | `dynamic-permissive` | `298fc481b7fb42aae5c4fec7a24074fe5784775afd02a9231ddd2e543a7d7510` |
| `proj-gdal` | `libspatialite` | `5.1.0` | `MPL-1.1` | `dynamic-permissive` | `0f3c7b9f99f6deeaae4933ec6e6249f5b601200211c9826aca10b1fd47b25da7` |
| `proj-gdal` | `libsqlite` | `3.55.0` | `blessing` | `dynamic-permissive` | `d54bb174f8366766280a1383561afb923c0053e9eb350d47ac72d670597fe66b` |
| `proj-gdal` | `libssh2` | `1.11.1` | `BSD-3-Clause` | `dynamic-permissive` | `39fecd90ac3ba723c9ee94d39de17d67ef013c1a99cd091f921beb716167331d` |
| `proj-gdal` | `libtiff` | `4.7.2` | `HPND` | `dynamic-permissive` | `fc42f52a57c2c246d75fe0f749bc65a90977e1cf110ff817fdd281bb0e314fbd` |
| `proj-gdal` | `libwebp-base` | `1.6.0` | `BSD-3-Clause` | `dynamic-permissive` | `4470d98d3178b0d45492eed4808afe421d2e7808352b8d06c2dc29166b75d94d` |
| `proj-gdal` | `libxml2-16` | `2.15.4` | `MIT` | `dynamic-permissive` | `644c4dacc70fdeba91fb073789d9efbcdb2442d389c0489764f0dede226a8849` |
| `proj-gdal` | `libzlib` | `1.3.2` | `Zlib` | `dynamic-permissive` | `49fabae8c6e54e79121eebd0e627f564c6680ae7b7c8bf8c49a604f3002a8a42` |
| `proj-gdal` | `lz4-c` | `1.11.1` | `BSD-2-Clause` | `dynamic-permissive` | `2a24b345cf469865d5d84d6daf4cc7b02cf135af1f88041c3933ac58ca523139` |
| `proj-gdal` | `minizip` | `4.2.2` | `Zlib` | `dynamic-permissive` | `f9d55c550c8e1afff703843db1f0b0eede0abe4f5c601f0ce4dabba3e98dff87` |
| `proj-gdal` | `muparser` | `2.3.5` | `MIT` | `dynamic-permissive` | `65c4ae59ba5b4b557b4ce79632fb0d01cdcfe0894ed742d9f129442353de7b4a` |
| `proj-gdal` | `openssl` | `3.6.5` | `Apache-2.0` | `dynamic-permissive` | `bc44625e0c6d83f3e02b5f6adc01e0e3ca7001d3d94e24959591a57f5a011b9a` |
| `proj-gdal` | `pcre2` | `10.49` | `BSD-3-Clause` | `dynamic-permissive` | `78f6df5c499f668989dc8967c6ab24af3e2529d0bf53ce983c7a8d713c39239f` |
| `proj-gdal` | `proj` | `9.9.0` | `MIT` | `dynamic-permissive` | `c389c09ba963c2e9288b77dab3ee817dc3edd4aeabd534d945c0760c9db14108` |
| `proj-gdal` | `snappy` | `1.3.1` | `BSD-3-Clause` | `dynamic-permissive` | `1db196cb4fa3ea79c6c7d6e2435e6673ba0432dda83a18c95c59c45969d6bb58` |
| `proj-gdal` | `xerces-c` | `3.3.0` | `Apache-2.0` | `dynamic-permissive` | `3fe6814b7acbd373943ef5c679ccd082c6d8cdc7982798e2dcf9b4eb57a4b339` |
| `proj-gdal` | `zstd` | `1.6.0` | `BSD-3-Clause` | `dynamic-permissive` | `695ba7625e42c1daf7d8bc1182ffa323c3792c56bda054bf29a2a4536b40b039` |
| `openusd-native` | `openusd` | `26.08` | `TOST-1.0 AND Apache-2.0 AND MIT AND BSD-2-Clause AND BSD-3-Clause AND JSON AND BSL-1.0` | `dynamic-permissive` | `b2a367d2caf253ca62d11ced54ef3f00b5479f97b988a9a3fd7e55f44ab1f64e` |
| `openusd-native` | `tbb` | `2023.2.0` | `Apache-2.0` | `dynamic-permissive` | `9942aa1c88b823753e50d24ef3c860ef13a90ac67e66f6fa5b5eb07c702d9bc6` |
| `openusd-native` | `tbb-devel` | `2023.2.0` | `Apache-2.0` | `dynamic-permissive` | `532f1ad4c71404479b6dedb7044e42c31f1cda9cabb9bebc7d31de3b512a4559` |
| `openusd-native` | `libmaterialx` | `1.39.5` | `Apache-2.0 AND MIT` | `dynamic-permissive` | `5842fb201b0c9b983e4eb3a0f4ef69227b205e9683b48a6d7c87dbc6d49f104a` |
| `openusd-native` | `libopensubdiv` | `3.7.0` | `TOST-1.0` | `dynamic-permissive` | `d16dfd654f1c051d51a46eaec821fe766ee02e4055da5a98f866773c1e77841a` |
| `openusd-native` | `libhwloc` | `2.15.0` | `BSD-3-Clause` | `dynamic-permissive` | `240368b73a984a1812dab5f7964ed03304950ad97466cd7ee347df9cc707629d` |
| `openusd-native` | `python` | `3.13.18` | `Python-2.0` | `dynamic-permissive` | `00eedbe88625925181052786c0af8237430436889b75bd0d3a696286c813b967` |
| `openusd-native` | `libzlib` | `1.3.2` | `Zlib` | `dynamic-permissive` | `49fabae8c6e54e79121eebd0e627f564c6680ae7b7c8bf8c49a604f3002a8a42` |

---

## 3. Embedded ML Weights & Neural Optimizer Attributions (NeDO)

The `core/numerics` crate (behind the opt-in `nedo` feature) embeds pretrained Neural Deformable Optimizer (NeDO) weights and GPU/CPU packing conventions derived from:

1. **`zhojyu/nedo`** — https://github.com/zhojyu/nedo (License: `Apache-2.0`; checkpoint `checkpoints/2026-12-05.pt`, SHA-256 `2be06733c735120e89ad008b1a79e216290a3026db9b83d5cb6389e06b3c498f`)
2. **`jethac/nedo-strix`** — https://github.com/jethac/nedo-strix (License: `Apache-2.0`; Copyright (c) 2026 Splatterface Games / Jetha)

### Verbatim `core/numerics/assets/nedo/NOTICE`

```text
Broadsword NeDO Weight Assets & Kernel Attribution Notice
==========================================================

This directory contains pretrained weight binaries and layout metadata for the
Neural Deformable Optimizer (NeDO), acquired under the Apache License 2.0.

1. Upstream Pretrained Optimizer (`zhojyu/nedo`)
   - Repository: https://github.com/zhojyu/nedo
   - License: Apache-2.0
   - Source checkpoint: `checkpoints/2026-12-05.pt` (462,235 bytes)
   - Checkpoint SHA-256: `2be06733c735120e89ad008b1a79e216290a3026db9b83d5cb6389e06b3c498f`
   - Architecture: `width=96`, `depth=1`, `khis=1` (9 input channels, 113,574 parameters, `initial_scale=1e-4`)

2. Rust + Vulkan/WGSL Weight Packing & Kernels (`jethac/nedo-strix`)
   - Repository: https://github.com/jethac/nedo-strix
   - License: Apache-2.0
   - Copyright (c) 2026 Splatterface Games / Jetha

3. Extracted Binary Blobs (`core/numerics/assets/nedo/`)
   - `nedo_2026_12_05_f16.bin`  (230,400 bytes)
     SHA-256: `04219c0ea4559d1c098a0237053e4678325a8afb328c463952fb0e13d49d5503`
   - `nedo_2026_12_05_f32.bin`  (460,800 bytes)
     SHA-256: `23462c774866ccaff66584130f6e306aecc15d9bf6435c5c58730c0de48cd0ac`
   - `nedo_2026_12_05_vecs.bin` (6,272 bytes)
     SHA-256: `12fb41c172a0276d26bb028f14740e85f958229b64928d7c224cbac590ced458`

No Python or PyTorch runtime is required; `core/numerics` verifies SHA-256
integrity on load in pure Rust (`std`).
```

---

## 4. Open Artist Assets, Test Fixtures & Fonts

| Asset / Fixture Set | Location | SPDX License | Attribution / Provenance |
|---|---|---|---|
| `AvatarSample_A.vrm` | `scratch/assets/open_human/AvatarSample_A.vrm` (outside git; documented in `PROVENANCE.md`) | `CC0-1.0` | VRoid/Pixiv VRM sample via https://github.com/madjin/vrm-samples (`SHA-256: b86b0b8a66d48911431d6f920a5211a974226f83aa672eca3f3dfade58ac346e`) |
| `LeePerrySmith.glb` + 4 PBR textures | `scratch/assets/open_human/LeePerrySmith.glb` (`Map-COL.jpg`, `Map-SPEC.jpg`, `Infinite-Level_02_*.jpg`) | `CC-BY-3.0` | Infinite-Realities 3D Head Scan by Lee Perry-Smith (CC-BY-3.0), sourced via https://github.com/mrdoob/three.js (`SHA-256: 402b8a8ac9f03232e6d64b5962929703a069daf99d3c49ac8eb0e48bedc9c576`) |
| Khronos `Box.glb` & screenshot | `projects/forge/domains/render/render/tests/fixtures/khronos/Box/` | `CC-BY-4.0` | Copyright 2017, Cesium (`KhronosGroup/glTF-Sample-Assets` commit `e124e8d8d7330a5372bc2b4d00d39a4a9d7997ea`) |
| Khronos `MetalRoughSpheres.glb` & screenshot | `projects/forge/domains/render/render/tests/fixtures/khronos/MetalRoughSpheres/` | `CC-BY-4.0` | Copyright 2017, Analytical Graphics, Inc., credits Ed Mackey (`KhronosGroup/glTF-Sample-Assets` commit `e124e8d8d7330a5372bc2b4d00d39a4a9d7997ea`) |
| OpenUSD `Kitchen_set` | `shared/native/openusd-fixtures/` | `TOST-1.0` | Pixar OpenUSD sample scene (`https://openusd.org/files/Kitchen_set.zip`) |
| Synthetic Test Fonts (`ForgeLatin`, `ForgeLatinBold`, `ForgeArabic`, `ForgeHebrew`, `ForgeDevanagari`) | `projects/forge/platform/text/tests/fonts/*.ttf` | `CC0-1.0 / MIT / Apache-2.0` | Project-authored OpenType/TrueType fixtures generated deterministically by `tests/common/sfnt_builder.rs` |
| Vector2D Conformance Suite PNGs | `projects/forge/platform/vector2d/tests/suite/` | `MIT / Apache-2.0` | Self-authored Broadsword / Forge conformance suite |

---

## 5. Apache License, Version 2.0 (Full Text)

The following full Apache License 2.0 text applies to all Apache-2.0 licensed crates, native components (`oidn`, `embree`, `opencolorio` OpenSSL, `openusd` TBB/MaterialX, `proj-gdal` lerc/xerces-c), and embedded NeDO weights (`zhojyu/nedo`, `jethac/nedo-strix`):

```text
Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.
```
