# Third-Party Notices and Supply-Chain Attributions

This document provides machine-verified third-party license notices, copyright attributions, and zero-GPL verification records for **Broadsword** and the **Forge** workspace.

> **Own-Code Licensing Status:** First-party Broadsword and Forge source code has **not** been assigned an outbound distribution license yet; see [`LICENSE.PENDING_USER_AUTH.md`](./LICENSE.PENDING_USER_AUTH.md) (Rule R1).

## Supply-Chain Zero-GPL Summary

- **Root Harness (`crates/broadsword`):** `1` workspace crate, `0` external third-party crates (pure Rust `std`-only).
- **Forge Workspace (`projects/forge`):** `100` workspace crates, `476` resolved external third-party crates (`cargo metadata --format-version 1 --offline --locked`), **0 GPL/AGPL-only crates** (dual-licensed `r-efi 7.2.0` (`MIT OR Apache-2.0 OR LGPL-2.1-or-later`) is consumed under `MIT` / `Apache-2.0`; `self_cell 1.3.0` (`Apache-2.0 OR GPL-2.0-only`) is consumed under `Apache-2.0`).
- **Native C/C++ Bundles (`shared/native/`):** `10` staged bundles (`0` GPL-linked libraries; dynamic unmodified LGPL only for `ffmpeg-lgpl`, `occt`, `proj-gdal`; `libx264`/`libx265`/`xvid` excluded; `libopenh264` enabled).
- **Automated Gate:** `python -I -B scripts/check_licenses.py` and `python -I -B scripts/native_deps.py verify-manifest`.

---

## 1. Forge Workspace Resolved Third-Party Rust Crates

Total resolved external crate packages from `cargo metadata --format-version 1 --offline --locked`: **476**.

Key adopted libraries include `egui` (`0.38.1`, `MIT OR Apache-2.0`), `faer` (`0.24.4`, `MIT`), `libm` (`0.2.16`, `MIT`), `wgpu` (`30.0.2`, `MIT OR Apache-2.0`), `rapier3d` (`0.36.1`, `Apache-2.0`), `parry3d` (`0.31.1`, `Apache-2.0`; both only in tests and yardsticks that compare our own engines with them, in nothing that is shipped), `robust` (`1.2.0`, `MIT/Apache-2.0`), `meshopt` (`0.7.0`, `MIT`), `rkyv` (`0.8.18`, `MIT`), `lz4_flex` (`0.14.2`, `MIT`), `rustfft` (`6.4.1`, `MIT OR Apache-2.0`), `tree-sitter` (`0.27.2`, `MIT`), `wasmi` (`2.0.5`, `MIT OR Apache-2.0`), `exr` (`1.74.3`, `BSD-3-Clause`), `png` (`0.17.16`, `MIT OR Apache-2.0`), `rustybuzz` (`0.20.1`, `MIT`), `ttf-parser` (`0.25.1`, `MIT OR Apache-2.0`), and `openusd` / `openusd-schemas` (`0.9.0`, `MIT OR Apache-2.0`). Pictures are compressed with the BC7 encoder of [Basis Universal](https://github.com/BinomialLLC/basis_universal) by Binomial LLC (`Apache-2.0`, unchanged), which `ctt-bc7f` (`0.7.1`) brings along as source. KTX2 files are read with `basisu` (`0.1.1`, `Apache-2.0`), a port of its transcoder to Rust, and `ruzstd` (`0.9.1`, `MIT`). The local avoidance in `platform/navigation` is our own code after the published ORCA method, as in RVO2 (Apache-2.0). Games decode FLAC, Vorbis and MP3 with Symphonia (`MPL-2.0`, unchanged; its source is at the address below) and Opus with `rusty-opus` (`BSD-3-Clause`).

| Crate | Version | SPDX License | Repository / Source | Authors |
|---|---|---|---|---|
| `accesskit` | `0.25.2` | `MIT OR Apache-2.0` | https://github.com/AccessKit/accesskit | The AccessKit contributors |
| `accesskit_atspi_common` | `0.21.2` | `MIT OR Apache-2.0` | https://github.com/AccessKit/accesskit | The AccessKit contributors |
| `accesskit_consumer` | `0.39.3` | `MIT OR Apache-2.0` | https://github.com/AccessKit/accesskit | The AccessKit contributors |
| `accesskit_unix` | `0.24.2` | `MIT OR Apache-2.0` | https://github.com/AccessKit/accesskit | The AccessKit contributors |
| `accesskit_windows` | `0.35.3` | `MIT OR Apache-2.0` | https://github.com/AccessKit/accesskit | The AccessKit contributors |
| `adler2` | `2.0.1` | `0BSD OR MIT OR Apache-2.0` | https://github.com/oyvindln/adler2 | Jonas Schievink <jonasschievink@gmail.com>, oyvindln <oyvindln@users.noreply.github.com> |
| `ahash` | `0.8.17` | `MIT OR Apache-2.0` | https://github.com/tkaitchuck/ahash | Tom Kaitchuck <Tom.Kaitchuck@gmail.com> |
| `aho-corasick` | `1.1.5` | `Unlicense OR MIT` | https://github.com/BurntSushi/aho-corasick | Andrew Gallant <jamslam@gmail.com> |
| `allocator-api2` | `0.2.22` | `MIT OR Apache-2.0` | https://github.com/zakarumych/allocator-api2 | Zakarum <zaq.dev@icloud.com> |
| `android_system_properties` | `0.1.7` | `MIT OR Apache-2.0` | https://github.com/nical/android_system_properties | Nicolas Silva <nical@fastmail.com> |
| `approx` | `0.5.1` | `Apache-2.0` | https://github.com/brendanzab/approx | Brendan Zabarauskas <bjzaba@yahoo.com.au> |
| `arrayvec` | `0.7.9` | `MIT OR Apache-2.0` | https://github.com/bluss/arrayvec | bluss |
| `ash` | `0.38.0+1.3.281` | `MIT OR Apache-2.0` | https://github.com/ash-rs/ash | Maik Klein <maikklein@googlemail.com>, Benjamin Saunders <ben.e.saunders@gmail.com>, Marijn Suijten <marijn@traverseresearch.nl> (+0 more) |
| `async-broadcast` | `0.7.2` | `MIT OR Apache-2.0` | https://github.com/smol-rs/async-broadcast | Stjepan Glavina <stjepang@gmail.com>, Yoshua Wuyts <yoshuawuyts@gmail.com>, Zeeshan Ali Khan <zeeshanak@gnome.org> |
| `async-channel` | `2.5.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/async-channel | Stjepan Glavina <stjepang@gmail.com> |
| `async-executor` | `1.14.1` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/async-executor | Stjepan Glavina <stjepang@gmail.com>, John Nunley <dev@notgull.net> |
| `async-io` | `2.7.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/async-io | Stjepan Glavina <stjepang@gmail.com> |
| `async-lock` | `3.5.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/async-lock | Stjepan Glavina <stjepang@gmail.com> |
| `async-process` | `2.6.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/async-process | Stjepan Glavina <stjepang@gmail.com> |
| `async-recursion` | `1.2.0` | `MIT OR Apache-2.0` | https://github.com/dcchut/async-recursion | Robert Usher <266585+dcchut@users.noreply.github.com> |
| `async-signal` | `0.2.15` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/async-signal | John Nunley <dev@notgull.net> |
| `async-task` | `4.8.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/async-task | Stjepan Glavina <stjepang@gmail.com> |
| `async-trait` | `0.1.92` | `MIT OR Apache-2.0` | https://github.com/dtolnay/async-trait | David Tolnay <dtolnay@gmail.com> |
| `atomic-waker` | `1.1.2` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/atomic-waker | Stjepan Glavina <stjepang@gmail.com>, Contributors to futures-rs |
| `atspi` | `0.29.0` | `Apache-2.0 OR MIT` | https://github.com/odilia-app/atspi | Alberto Tirla <albertotirla@gmail.com>, DataTriny <datatriny@gmail.com>, Luuk van der Duim <luukvanderduim@gmail.com> |
| `atspi-common` | `0.13.0` | `Apache-2.0 OR MIT` | https://github.com/odilia-app/atspi | atspi-common |
| `atspi-proxies` | `0.13.0` | `Apache-2.0 OR MIT` | https://github.com/odilia-app/atspi | atspi-proxies |
| `autocfg` | `1.5.1` | `Apache-2.0 OR MIT` | https://github.com/cuviper/autocfg | Josh Stone <cuviper@gmail.com> |
| `base64` | `0.13.1` | `MIT/Apache-2.0` | https://github.com/marshallpierce/rust-base64 | Alice Maz <alice@alicemaz.com>, Marshall Pierce <marshall@mpierce.org> |
| `basisu` | `0.1.1` | `Apache-2.0` | https://github.com/marcogomez/basisu | *(not specified in Cargo metadata)* |
| `bit-set` | `0.10.0` | `Apache-2.0 OR MIT` | https://github.com/contain-rs/bit-set | Alexis Beingessner <a.beingessner@gmail.com> |
| `bit-vec` | `0.9.1` | `Apache-2.0 OR MIT` | https://github.com/contain-rs/bit-vec | Alexis Beingessner <a.beingessner@gmail.com> |
| `bit_field` | `0.10.4` | `MIT OR Apache-2.0` | https://github.com/phil-opp/rust-bit-field | Philipp Oppermann <dev@phil-opp.com> |
| `bitflags` | `1.3.2` | `MIT/Apache-2.0` | https://github.com/bitflags/bitflags | The Rust Project Developers |
| `bitflags` | `2.13.2` | `MIT OR Apache-2.0` | https://github.com/bitflags/bitflags | The Rust Project Developers |
| `block2` | `0.6.2` | `MIT` | https://github.com/madsmtm/objc2 | Mads Marquart <mads@marquart.dk> |
| `blocking` | `1.7.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/blocking | blocking |
| `bstr` | `1.14.0` | `MIT OR Apache-2.0` | https://github.com/BurntSushi/bstr | Andrew Gallant <jamslam@gmail.com> |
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
| `chacha20` | `0.10.2` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/stream-ciphers | RustCrypto Developers |
| `codespan-reporting` | `0.13.1` | `Apache-2.0` | https://github.com/brendanzab/codespan | Brendan Zabarauskas <bjzaba@yahoo.com.au> |
| `color` | `0.3.3` | `Apache-2.0 OR MIT` | https://github.com/linebender/color | color |
| `concurrent-queue` | `2.5.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/concurrent-queue | Stjepan Glavina <stjepang@gmail.com>, Taiki Endo <te316e89@gmail.com>, John Nunley <dev@notgull.net> |
| `constant_time_eq` | `0.6.2` | `CC0-1.0 OR MIT-0 OR Apache-2.0` | https://codeberg.org/cesarb/constant_time_eq | Cesar Eduardo Barros <cesarb@cesarb.eti.br> |
| `core_maths` | `0.1.1` | `MIT` | https://github.com/robertbastian/core_maths | Robert Bastian <me@robertbastian.dev |
| `corosensei` | `0.3.4` | `MIT OR Apache-2.0` | https://github.com/Amanieu/corosensei | Amanieu d'Antras <amanieu@gmail.com> |
| `cpufeatures` | `0.3.2` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/utils | RustCrypto Developers |
| `crc32fast` | `1.5.6` | `MIT OR Apache-2.0` | https://github.com/srijs/rust-crc32fast | Sam Rijs <srijs@airpost.net>, Alex Crichton <alex@alexcrichton.com> |
| `crossbeam-deque` | `0.8.8` | `MIT OR Apache-2.0` | https://github.com/crossbeam-rs/crossbeam | *(not specified in Cargo metadata)* |
| `crossbeam-epoch` | `0.9.21` | `MIT OR Apache-2.0` | https://github.com/crossbeam-rs/crossbeam | *(not specified in Cargo metadata)* |
| `crossbeam-utils` | `0.8.23` | `MIT OR Apache-2.0` | https://github.com/crossbeam-rs/crossbeam | *(not specified in Cargo metadata)* |
| `crunchy` | `0.2.4` | `MIT` | https://github.com/eira-fransham/crunchy | Eira Fransham <jackefransham@gmail.com> |
| `ctt-bc7f` | `0.7.1` | `(MIT OR Apache-2.0 OR Zlib) AND Apache-2.0` | https://github.com/cwfitzgerald/ctt | The ctt developers |
| `defer` | `0.2.1` | `MIT/Apache-2.0` | https://github.com/andrewhickman/defer/ | Andrew Hickman <andrew.hickman1@sky.com>, Zakarum <zaq.dev@icloud.com> |
| `derive_more` | `2.1.1` | `MIT` | https://github.com/JelteF/derive_more | Jelte Fennema <github-tech@jeltef.nl> |
| `derive_more-impl` | `2.1.1` | `MIT` | https://github.com/JelteF/derive_more | Jelte Fennema <github-tech@jeltef.nl> |
| `dispatch2` | `0.3.1` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/madsmtm/objc2 | Mads Marquart <mads@marquart.dk>, Mary <mary@mary.zone> |
| `dlib` | `0.5.3` | `MIT` | https://github.com/elinorbgr/dlib | Elinor Berger <elinor@safaradeg.net> |
| `document-features` | `0.2.12` | `MIT OR Apache-2.0` | https://github.com/slint-ui/document-features | Slint Developers <info@slint.dev> |
| `downcast-rs` | `2.0.2` | `MIT OR Apache-2.0` | https://github.com/marcianx/downcast-rs | *(not specified in Cargo metadata)* |
| `dyn-stack` | `0.13.2` | `MIT` | https://codeberg.org/sarah-quinones/dyn-stack | sarah <> |
| `dyn-stack-macros` | `0.1.3` | `MIT` | https://github.com/kitegi/dynstack/ | sarah quiñones<sarah@veganb.tw> |
| `ecolor` | `0.38.1` | `MIT OR Apache-2.0` | https://github.com/emilk/egui | Emil Ernerfeldt <emil.ernerfeldt@gmail.com>, Andreas Reich <reichandreas@gmx.de> |
| `egui` | `0.38.1` | `MIT OR Apache-2.0` | https://github.com/emilk/egui | Emil Ernerfeldt <emil.ernerfeldt@gmail.com> |
| `egui-wgpu` | `0.38.1` | `MIT OR Apache-2.0` | https://github.com/emilk/egui/tree/main/crates/egui-wgpu | Nils Hasenbanck <nils@hasenbanck.de>, embotech <opensource@embotech.com>, Emil Ernerfeldt <emil.ernerfeldt@gmail.com> |
| `egui_tiles` | `0.19.0` | `MIT OR Apache-2.0` | https://github.com/rerun-io/egui_crates | Emil Ernerfeldt <emil.ernerfeldt@gmail.com>, rerun.io <opensource@rerun.io> |
| `either` | `1.19.0` | `MIT OR Apache-2.0` | https://github.com/rayon-rs/either | *(not specified in Cargo metadata)* |
| `emath` | `0.38.1` | `MIT OR Apache-2.0` | https://github.com/emilk/egui/tree/main/crates/emath | Emil Ernerfeldt <emil.ernerfeldt@gmail.com> |
| `ena` | `0.14.4` | `MIT OR Apache-2.0` | https://github.com/rust-lang/ena | Niko Matsakis <niko@alum.mit.edu> |
| `endi` | `1.1.1` | `MIT` | https://github.com/zeenix/endi | Zeeshan Ali Khan <zeenix@gmail.com> |
| `enum-as-inner` | `0.6.1` | `MIT/Apache-2.0` | https://github.com/bluejekyll/enum-as-inner | Benjamin Fry <benjaminfry@me.com> |
| `enumflags2` | `0.7.12` | `MIT OR Apache-2.0` | https://github.com/meithecatte/enumflags2 | maik klein <maikklein@googlemail.com>, Maja Kądziołka <maya@compilercrim.es> |
| `enumflags2_derive` | `0.7.12` | `MIT OR Apache-2.0` | https://github.com/meithecatte/enumflags2 | maik klein <maikklein@googlemail.com>, Maja Kądziołka <maya@compilercrim.es> |
| `enumn` | `0.1.14` | `MIT OR Apache-2.0` | https://github.com/dtolnay/enumn | David Tolnay <dtolnay@gmail.com> |
| `epaint` | `0.38.1` | `MIT OR Apache-2.0` | https://github.com/emilk/egui/tree/main/crates/epaint | Emil Ernerfeldt <emil.ernerfeldt@gmail.com> |
| `equator` | `0.2.2` | `MIT` | https://github.com/sarah-ek/equator/ | sarah <> |
| `equator` | `0.6.0` | `MIT` | https://github.com/sarah-ek/equator/ | sarah <> |
| `equator-macro` | `0.2.1` | `MIT` | https://github.com/sarah-ek/equator/ | sarah <> |
| `equator-macro` | `0.6.0` | `MIT` | https://github.com/sarah-ek/equator/ | sarah <> |
| `equivalent` | `1.0.3` | `Apache-2.0 OR MIT` | https://github.com/indexmap-rs/equivalent | *(not specified in Cargo metadata)* |
| `errno` | `0.3.15` | `MIT OR Apache-2.0` | https://github.com/lambda-fairy/rust-errno | Chris Wong <lambda.fairy@gmail.com>, Dan Gohman <dev@sunfishcode.online> |
| `euclid` | `0.22.14` | `MIT OR Apache-2.0` | https://github.com/servo/euclid | The Servo Project Developers |
| `event-listener` | `5.4.2` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/event-listener | Stjepan Glavina <stjepang@gmail.com>, John Nunley <dev@notgull.net> |
| `event-listener-strategy` | `0.5.4` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/event-listener-strategy | John Nunley <dev@notgull.net> |
| `exr` | `1.74.3` | `BSD-3-Clause` | https://github.com/johannesvollmer/exrs | johannesvollmer <contact@johannesvollmer.com> |
| `faer` | `0.24.4` | `MIT` | https://codeberg.org/sarah-quinones/faer | sarah quiñones <sarah@veganb.tw> |
| `faer-traits` | `0.24.0` | `MIT` | https://codeberg.org/sarah-quinones/faer | sarah quiñones <sarah@veganb.tw> |
| `fastrand` | `2.5.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/fastrand | Stjepan Glavina <stjepang@gmail.com> |
| `fdeflate` | `0.3.7` | `MIT OR Apache-2.0` | https://github.com/image-rs/fdeflate | The image-rs Developers |
| `fearless_simd` | `1.4.0` | `Apache-2.0 OR MIT` | https://github.com/linebender/fearless_simd | Raph Levien <raph.levien@gmail.com> |
| `fearless_simd_macros` | `0.1.0` | `Apache-2.0 OR MIT` | https://github.com/linebender/fearless_simd | Sergey "Shnatsel" Davidoff <shnatsel@gmail.com> |
| `find-msvc-tools` | `0.1.17` | `MIT OR Apache-2.0` | https://github.com/rust-lang/cc-rs | *(not specified in Cargo metadata)* |
| `flate2` | `1.1.11` | `MIT OR Apache-2.0` | https://github.com/rust-lang/flate2-rs | Alex Crichton <alex@alexcrichton.com>, Josh Triplett <josh@joshtriplett.org> |
| `float-cmp` | `0.10.0` | `MIT` | https://github.com/mikedilger/float-cmp | Mike Dilger <mike@mikedilger.com> |
| `fnv` | `1.0.7` | `Apache-2.0 / MIT` | https://github.com/servo/rust-fnv | Alex Crichton <alex@alexcrichton.com> |
| `foldhash` | `0.1.5` | `Zlib` | https://github.com/orlp/foldhash | Orson Peters <orsonpeters@gmail.com> |
| `foldhash` | `0.2.0` | `Zlib` | https://github.com/orlp/foldhash | Orson Peters <orsonpeters@gmail.com> |
| `font-types` | `0.12.7` | `MIT OR Apache-2.0` | https://github.com/googlefonts/fontations | font-types |
| `futures-core` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs | *(not specified in Cargo metadata)* |
| `futures-io` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs | futures-io |
| `futures-lite` | `2.7.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/futures-lite | Stjepan Glavina <stjepang@gmail.com>, Contributors to futures-rs |
| `futures-macro` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/futures-rs | futures-macro |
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
| `getrandom` | `0.2.17` | `MIT OR Apache-2.0` | https://github.com/rust-random/getrandom | The Rand Project Developers |
| `getrandom` | `0.4.4` | `MIT OR Apache-2.0` | https://github.com/rust-random/getrandom | The Rand Project Developers |
| `gl_generator` | `0.14.0` | `Apache-2.0` | https://github.com/brendanzab/gl-rs/ | Brendan Zabarauskas <bjzaba@yahoo.com.au>, Corey Richardson, Arseny Kapoulkine |
| `glam` | `0.30.10` | `MIT OR Apache-2.0` | https://github.com/bitshifter/glam-rs | Cameron Hart <cameron.hart@gmail.com> |
| `glam` | `0.31.1` | `MIT OR Apache-2.0` | https://github.com/bitshifter/glam-rs | Cameron Hart <cameron.hart@gmail.com> |
| `glam` | `0.32.1` | `MIT OR Apache-2.0` | https://github.com/bitshifter/glam-rs | Cameron Hart <cameron.hart@gmail.com> |
| `glam` | `0.33.12` | `MIT OR Apache-2.0` | https://github.com/bitshifter/glam-rs | *(not specified in Cargo metadata)* |
| `glamx` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/dimforge/glamx | Sébastien Crozet <developer@crozet.re> |
| `glifo` | `0.5.0` | `Apache-2.0 OR MIT` | https://github.com/linebender/vello | glifo |
| `glow` | `0.17.0` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/grovesNL/glow | Joshua Groves <josh@joshgroves.com>, Dzmitry Malyshau <kvarkus@gmail.com> |
| `gltf` | `1.4.1` | `MIT OR Apache-2.0` | https://github.com/gltf-rs/gltf | David Harvey-Macaulay <alteous@outlook.com> |
| `gltf-derive` | `1.4.1` | `MIT OR Apache-2.0` | https://github.com/gltf-rs/gltf | David Harvey-Macaulay <alteous@outlook.com> |
| `gltf-json` | `1.4.1` | `MIT OR Apache-2.0` | https://github.com/gltf-rs/gltf | David Harvey-Macaulay <alteous@outlook.com> |
| `glutin_wgl_sys` | `0.6.1` | `Apache-2.0` | https://github.com/rust-windowing/glutin | Kirill Chibisov <contact@kchibisov.com> |
| `gpu-allocator` | `0.28.0` | `MIT OR Apache-2.0` | https://github.com/Traverse-Research/gpu-allocator | Traverse Research <opensource@traverseresearch.nl> |
| `guillotiere` | `0.7.0` | `MIT/Apache-2.0` | https://github.com/nical/guillotiere | Nicolas Silva <nical@fastmail.com> |
| `half` | `2.7.1` | `MIT OR Apache-2.0` | https://github.com/VoidStarKat/half-rs | Kathryn Long <squeeself@gmail.com> |
| `harfrust` | `0.15.0` | `MIT` | https://github.com/harfbuzz/harfrust | harfrust |
| `hash32` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/japaric/hash32 | Jorge Aparicio <jorge@japaric.io> |
| `hashbrown` | `0.15.5` | `MIT OR Apache-2.0` | https://github.com/rust-lang/hashbrown | Amanieu d'Antras <amanieu@gmail.com> |
| `hashbrown` | `0.16.1` | `MIT OR Apache-2.0` | https://github.com/rust-lang/hashbrown | Amanieu d'Antras <amanieu@gmail.com> |
| `hashbrown` | `0.17.2` | `MIT OR Apache-2.0` | https://github.com/rust-lang/hashbrown | *(not specified in Cargo metadata)* |
| `heapless` | `0.8.0` | `MIT OR Apache-2.0` | https://github.com/rust-embedded/heapless | Jorge Aparicio <jorge@japaric.io>, Per Lindgren <per.lindgren@ltu.se>, Emil Fresk <emil.fresk@gmail.com> |
| `heck` | `0.5.0` | `MIT OR Apache-2.0` | https://github.com/withoutboats/heck | *(not specified in Cargo metadata)* |
| `hermit-abi` | `0.5.3` | `MIT OR Apache-2.0` | https://github.com/hermit-os/hermit-rs | *(not specified in Cargo metadata)* |
| `hex` | `0.4.3` | `MIT OR Apache-2.0` | https://github.com/KokaKiwi/rust-hex | KokaKiwi <kokakiwi@kokakiwi.net> |
| `image` | `0.25.2` | `MIT OR Apache-2.0` | https://github.com/image-rs/image | The image-rs Developers |
| `indexmap` | `2.14.2` | `Apache-2.0 OR MIT` | https://github.com/indexmap-rs/indexmap | *(not specified in Cargo metadata)* |
| `inflections` | `1.1.1` | `MIT` | https://docs.rs/inflections | Caleb Meredith <calebmeredith8@gmail.com> |
| `interpol` | `0.2.1` | `MIT` | https://github.com/tanakh/interpol | Hideyuki Tanaka <tanaka.hideyuki@gmail.com> |
| `itertools` | `0.15.0` | `MIT OR Apache-2.0` | https://github.com/rust-itertools/itertools | bluss |
| `itoa` | `1.0.19` | `MIT OR Apache-2.0` | https://github.com/dtolnay/itoa | David Tolnay <dtolnay@gmail.com> |
| `jni-sys` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/jni-rs/jni-sys | Steven Fackler <sfackler@gmail.com> |
| `jni-sys` | `0.4.1` | `MIT OR Apache-2.0` | https://github.com/jni-rs/jni-sys | Steven Fackler <sfackler@gmail.com>, Robert Bragg <robert@sixbynine.org> |
| `jni-sys-macros` | `0.4.1` | `MIT OR Apache-2.0` | https://github.com/jni-rs/jni-sys | Robert Bragg <robert@sixbynine.org> |
| `jobserver` | `0.1.36` | `MIT OR Apache-2.0` | https://github.com/rust-lang/jobserver-rs | Alex Crichton <alex@alexcrichton.com> |
| `jpeg-encoder` | `0.6.1` | `(MIT OR Apache-2.0) AND IJG` | https://github.com/vstroebel/jpeg-encoder | Volker Ströbel <volkerstroebel@mysurdity.de> |
| `js-sys` | `0.3.107` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/js-sys | The wasm-bindgen Developers |
| `khronos-egl` | `6.0.0` | `MIT/Apache-2.0` | https://github.com/timothee-haudebourg/khronos-egl | Timothée Haudebourg <author@haudebourg.net>, Sean Kerr <sean@metatomic.io> |
| `khronos_api` | `3.1.0` | `Apache-2.0` | https://github.com/brendanzab/gl-rs/ | Brendan Zabarauskas <bjzaba@yahoo.com.au>, Corey Richardson, Arseny Kapoulkine (+1 more) |
| `kurbo` | `0.13.2` | `Apache-2.0 OR MIT` | https://github.com/linebender/kurbo | kurbo |
| `lazy_static` | `1.5.1` | `MIT OR Apache-2.0` | https://github.com/rust-lang-nursery/lazy-static.rs | Marvin Löbel <loebel.marvin@gmail.com> |
| `leb128fmt` | `0.1.0` | `MIT OR Apache-2.0` | https://github.com/bluk/leb128fmt | Bryant Luk <code@bryantluk.com> |
| `lebe` | `0.5.3` | `BSD-3-Clause` | https://github.com/johannesvollmer/lebe | johannesvollmer <contact@johannesvollmer.com> |
| `libc` | `0.2.191` | `MIT OR Apache-2.0` | https://github.com/rust-lang/libc | *(not specified in Cargo metadata)* |
| `libloading` | `0.8.9` | `ISC` | https://github.com/nagisa/rust_libloading/ | Simonas Kazlauskas <libloading@kazlauskas.me> |
| `libm` | `0.2.16` | `MIT` | https://github.com/rust-lang/compiler-builtins | Alex Crichton <alex@alexcrichton.com>, Amanieu d'Antras <amanieu@gmail.com>, Jorge Aparicio <japaricious@gmail.com> (+1 more) |
| `linebender_resource_handle` | `0.1.1` | `Apache-2.0 OR MIT` | https://github.com/linebender/raw_resource_handle | linebender_resource_handle |
| `linux-raw-sys` | `0.12.1` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/sunfishcode/linux-raw-sys | Dan Gohman <dev@sunfishcode.online> |
| `litrs` | `1.1.0` | `MIT OR Apache-2.0` | https://github.com/LukasKalbertodt/litrs | Lukas Kalbertodt <lukas.kalbertodt@gmail.com> |
| `lock_api` | `0.4.14` | `MIT OR Apache-2.0` | https://github.com/Amanieu/parking_lot | Amanieu d'Antras <amanieu@gmail.com> |
| `log` | `0.4.35` | `MIT OR Apache-2.0` | https://github.com/rust-lang/log | The Rust Project Developers |
| `logos` | `0.16.2` | `MIT OR Apache-2.0` | https://github.com/maciejhirsz/logos | Maciej Hirsz <hello@maciej.codes>, Jérome Eertmans (maintainer) <jeertmans@icloud.com> |
| `logos-codegen` | `0.16.2` | `MIT OR Apache-2.0` | https://github.com/maciejhirsz/logos | Maciej Hirsz <hello@maciej.codes>, Jérome Eertmans (maintainer) <jeertmans@icloud.com> |
| `logos-derive` | `0.16.2` | `MIT OR Apache-2.0` | https://github.com/maciejhirsz/logos | Maciej Hirsz <hello@maciej.codes>, Jérome Eertmans (maintainer) <jeertmans@icloud.com> |
| `lru-slab` | `0.1.3` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/Ralith/lru-slab | Benjamin Saunders <ben.e.saunders@gmail.com> |
| `luau0-src` | `0.24.1+luau748` | `MIT` | https://github.com/mlua-rs/luau-src-rs | Aleksandr Orlenko; bundles Luau 0.748, Copyright (c) 2019-2024 Roblox Corporation, Copyright (c) 1994-2019 Lua.org, PUC-Rio |
| `lz4_flex` | `0.14.2` | `MIT` | https://github.com/pseitz/lz4_flex | Pascal Seitz <pascal.seitz@gmail.com>, Arthur Silva <arthurprs@gmail.com>, ticki <Ticki@users.noreply.github.com> |
| `matrixmultiply` | `0.3.11` | `MIT/Apache-2.0` | https://github.com/bluss/matrixmultiply/ | bluss, R. Janis Goldschmidt |
| `maybe-dangling` | `0.1.2` | `Zlib OR MIT OR Apache-2.0` | https://github.com/danielhenrymantilla/maybe-dangling.rs | Daniel Henry-Mantilla <daniel.henry.mantilla@gmail.com> |
| `memchr` | `2.8.4` | `Unlicense OR MIT` | https://github.com/BurntSushi/memchr | Andrew Gallant <jamslam@gmail.com>, bluss |
| `memoffset` | `0.9.1` | `MIT` | https://github.com/Gilnaa/memoffset | Gilad Naaman <gilad.naaman@gmail.com> |
| `meshopt` | `0.7.0` | `MIT OR Apache-2.0` | https://github.com/gwihlidal/meshopt-rs | Graham Wihlidal <graham@wihlidal.ca> |
| `miniz_oxide` | `0.8.9` | `MIT OR Zlib OR Apache-2.0` | https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide | Frommi <daniil.liferenko@gmail.com>, oyvindln <oyvindln@users.noreply.github.com>, Rich Geldreich richgel99@gmail.com |
| `miniz_oxide` | `0.9.1` | `MIT OR Zlib OR Apache-2.0` | https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide | Frommi <daniil.liferenko@gmail.com>, oyvindln <oyvindln@users.noreply.github.com>, Rich Geldreich richgel99@gmail.com |
| `mlua` | `0.12.3` | `MIT` | https://github.com/mlua-rs/mlua | Aleksandr Orlenko <zxteam@pm.me>, kyren <catherine@kyju.org> |
| `mlua-sys` | `0.14.0` | `MIT` | https://github.com/mlua-rs/mlua | Aleksandr Orlenko <zxteam@pm.me> |
| `multiversion` | `0.8.1` | `MIT OR Apache-2.0` | https://github.com/calebzulawski/multiversion | Caleb Zulawski <caleb.zulawski@gmail.com> |
| `multiversion-macros` | `0.8.1` | `MIT OR Apache-2.0` | https://github.com/calebzulawski/multiversion | Caleb Zulawski <caleb.zulawski@gmail.com> |
| `munge` | `0.4.7` | `MIT` | https://github.com/djkoloski/munge | David Koloski <djkoloski@gmail.com> |
| `munge_macro` | `0.4.7` | `MIT` | https://github.com/djkoloski/munge | David Koloski <djkoloski@gmail.com> |
| `naga` | `30.0.2` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `naga-types` | `30.0.2` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `nalgebra` | `0.35.0` | `Apache-2.0` | https://github.com/dimforge/nalgebra | Sébastien Crozet <developer@crozet.re> |
| `nalgebra-macros` | `0.3.0` | `Apache-2.0` | https://github.com/dimforge/nalgebra | Andreas Longva, Sébastien Crozet <developer@crozet.re> |
| `nano-gemm` | `0.2.2` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | *(not specified in Cargo metadata)* |
| `nano-gemm-c32` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `nano-gemm-c64` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `nano-gemm-codegen` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `nano-gemm-core` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `nano-gemm-f32` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `nano-gemm-f64` | `0.2.1` | `MIT` | https://github.com/sarah-ek/nano-gemm/ | sarah <> |
| `ndk-sys` | `0.6.0+11769913` | `MIT OR Apache-2.0` | https://github.com/rust-mobile/ndk | The Rust Windowing contributors |
| `nix` | `0.32.0` | `MIT` | https://github.com/nix-rust/nix | *(not specified in Cargo metadata)* |
| `nohash-hasher` | `0.2.0` | `Apache-2.0 OR MIT` | https://github.com/paritytech/nohash-hasher | Parity Technologies <admin@parity.io> |
| `num-bigint` | `0.4.8` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-bigint | The Rust Project Developers |
| `num-complex` | `0.4.6` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-complex | The Rust Project Developers |
| `num-derive` | `0.5.1` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-derive | The Rust Project Developers |
| `num-integer` | `0.1.47` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-integer | The Rust Project Developers |
| `num-rational` | `0.4.2` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-rational | The Rust Project Developers |
| `num-traits` | `0.2.19` | `MIT OR Apache-2.0` | https://github.com/rust-num/num-traits | The Rust Project Developers |
| `num_cpus` | `1.17.0` | `MIT OR Apache-2.0` | https://github.com/seanmonstar/num_cpus | Sean McArthur <sean@seanmonstar.com> |
| `objc2` | `0.6.5` | `MIT` | https://github.com/madsmtm/objc2 | Mads Marquart <mads@marquart.dk> |
| `objc2-app-kit` | `0.3.2` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/madsmtm/objc2 | See repository |
| `objc2-core-foundation` | `0.3.2` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/madsmtm/objc2 | objc2-core-foundation |
| `objc2-core-graphics` | `0.3.2` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/madsmtm/objc2 | objc2-core-graphics |
| `objc2-encode` | `4.1.0` | `MIT` | https://github.com/madsmtm/objc2 | Mads Marquart <mads@marquart.dk> |
| `objc2-foundation` | `0.3.2` | `MIT` | https://github.com/madsmtm/objc2 | objc2-foundation |
| `objc2-io-surface` | `0.3.2` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/madsmtm/objc2 | objc2-io-surface |
| `objc2-metal` | `0.3.2` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/madsmtm/objc2 | objc2-metal |
| `objc2-quartz-core` | `0.3.2` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/madsmtm/objc2 | objc2-quartz-core |
| `objc2-uniform-type-identifiers` | `0.3.2` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/madsmtm/objc2 | See repository |
| `once_cell` | `1.21.4` | `MIT OR Apache-2.0` | https://github.com/matklad/once_cell | Aleksey Kladov <aleksey.kladov@gmail.com> |
| `openusd` | `0.9.0` | `MIT` | https://github.com/mxpv/openusd | *(not specified in Cargo metadata)* |
| `openusd-build` | `0.9.0` | `MIT` | https://github.com/mxpv/openusd | *(not specified in Cargo metadata)* |
| `openusd-schemas` | `0.9.0` | `MIT` | https://github.com/mxpv/openusd | *(not specified in Cargo metadata)* |
| `ordered-float` | `5.5.1` | `MIT` | https://github.com/reem/rust-ordered-float | Jonathan Reem <jonathan.reem@gmail.com>, Matt Brubeck <mbrubeck@limpet.net> |
| `ordered-stream` | `0.2.1` | `MIT OR Apache-2.0` | https://github.com/z-galaxy/ordered-stream | Daniel De Graaf <code@danieldg.net>, Zeeshan Ali Khan <zeenix@z-gala.xyz> |
| `parking` | `2.2.1` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/parking | Stjepan Glavina <stjepang@gmail.com>, The Rust Project Developers |
| `parking_lot` | `0.12.5` | `MIT OR Apache-2.0` | https://github.com/Amanieu/parking_lot | Amanieu d'Antras <amanieu@gmail.com> |
| `parking_lot_core` | `0.9.12` | `MIT OR Apache-2.0` | https://github.com/Amanieu/parking_lot | Amanieu d'Antras <amanieu@gmail.com> |
| `parry3d` | `0.31.1` | `Apache-2.0` | https://github.com/dimforge/parry | Sébastien Crozet <developer@crozet.re> |
| `paste` | `1.0.15` | `MIT OR Apache-2.0` | https://github.com/dtolnay/paste | David Tolnay <dtolnay@gmail.com> |
| `peniko` | `0.6.1` | `Apache-2.0 OR MIT` | https://github.com/linebender/peniko | peniko |
| `percent-encoding` | `2.3.2` | `MIT OR Apache-2.0` | https://github.com/servo/rust-url/ | The rust-url developers |
| `phf` | `0.14.0` | `MIT` | https://github.com/rust-phf/rust-phf | Steven Fackler <sfackler@gmail.com> |
| `phf_generator` | `0.14.0` | `MIT` | https://github.com/rust-phf/rust-phf | Steven Fackler <sfackler@gmail.com> |
| `phf_macros` | `0.14.0` | `MIT` | https://github.com/rust-phf/rust-phf | Steven Fackler <sfackler@gmail.com> |
| `phf_shared` | `0.14.0` | `MIT` | https://github.com/rust-phf/rust-phf | Steven Fackler <sfackler@gmail.com> |
| `pin-project-lite` | `0.2.19` | `Apache-2.0 OR MIT` | https://github.com/taiki-e/pin-project-lite | *(not specified in Cargo metadata)* |
| `piper` | `0.2.5` | `MIT OR Apache-2.0` | https://github.com/smol-rs/piper | Stjepan Glavina <stjepang@gmail.com>, John Nunley <dev@notgull.net> |
| `pkg-config` | `0.3.34` | `MIT OR Apache-2.0` | https://github.com/rust-lang/pkg-config-rs | Alex Crichton <alex@alexcrichton.com> |
| `png` | `0.17.16` | `MIT OR Apache-2.0` | https://github.com/image-rs/image-png | The image-rs Developers |
| `polling` | `3.12.0` | `Apache-2.0 OR MIT` | https://github.com/smol-rs/polling | Stjepan Glavina <stjepang@gmail.com>, John Nunley <dev@notgull.net> |
| `pollster` | `0.4.0` | `Apache-2.0/MIT` | https://github.com/zesterer/pollster | Joshua Barretto <joshua.s.barretto@gmail.com> |
| `pollster` | `1.0.3` | `MIT OR Apache-2.0` | https://github.com/zesterer/pollster | Joshua Barretto <joshua@jsbarretto.com> |
| `polycool` | `0.4.0` | `MIT OR Apache-2.0` | https://github.com/linebender/kurbo | polycool |
| `portable-atomic` | `1.15.0` | `Apache-2.0 OR MIT` | https://github.com/taiki-e/portable-atomic | portable-atomic |
| `portable-atomic-util` | `0.2.8` | `Apache-2.0 OR MIT` | https://github.com/taiki-e/portable-atomic-util | portable-atomic-util |
| `presser` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/EmbarkStudios/presser | Embark <opensource@embark-studios.com>, Gray Olson <gray@grayolson.com |
| `prettyplease` | `0.3.0` | `MIT OR Apache-2.0` | https://github.com/dtolnay/prettyplease | David Tolnay <dtolnay@gmail.com> |
| `primal-check` | `0.3.4` | `MIT OR Apache-2.0` | https://github.com/huonw/primal | Huon Wilson <dbau.pp@gmail.com> |
| `private-gemm-x86` | `0.1.22` | `MIT` | https://github.com/sarah-quinones/gemm-x64-v2/ | sarah quiñones <sarah@veganb.tw> |
| `proc-macro-crate` | `3.5.0` | `MIT OR Apache-2.0` | https://github.com/bkchr/proc-macro-crate | Bastian Köcher <git@kchr.de> |
| `proc-macro2` | `1.0.107` | `MIT OR Apache-2.0` | https://github.com/dtolnay/proc-macro2 | David Tolnay <dtolnay@gmail.com>, Alex Crichton <alex@alexcrichton.com> |
| `profiling` | `1.0.18` | `MIT OR Apache-2.0` | https://github.com/aclysma/profiling | Philip Degarmo <aclysma@gmail.com> |
| `profiling-procmacros` | `1.0.18` | `MIT OR Apache-2.0` | https://github.com/aclysma/profiling | Philip Degarmo <aclysma@gmail.com> |
| `ptr_meta` | `0.3.2` | `MIT` | https://github.com/rkyv/ptr_meta | David Koloski <djkoloski@gmail.com> |
| `ptr_meta_derive` | `0.3.2` | `MIT` | https://github.com/rkyv/ptr_meta | David Koloski <djkoloski@gmail.com> |
| `pulp` | `0.22.3` | `MIT` | https://github.com/sarah-quinones/pulp/ | sarah quiñones <sarah@veganb.tw> |
| `pulp-wasm-simd-flag` | `0.1.1` | `MIT` | https://github.com/sarah-quinones/pulp/ | sarah quiñones <sarah@veganb.tw> |
| `qd` | `0.8.0` | `MIT` | https://github.com/sarah-quinones/qd/ | sarah <> |
| `quinn-proto` | `0.11.19` | `MIT OR Apache-2.0` | https://github.com/quinn-rs/quinn | — |
| `quote` | `1.0.47` | `MIT OR Apache-2.0` | https://github.com/dtolnay/quote | David Tolnay <dtolnay@gmail.com> |
| `r-efi` | `7.2.0` | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | https://github.com/r-efi/r-efi | *(not specified in Cargo metadata)* |
| `rancor` | `0.1.3` | `MIT` | https://github.com/rkyv/rancor | David Koloski <djkoloski@gmail.com> |
| `rand` | `0.10.5` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand | The Rand Project Developers, The Rust Project Developers |
| `rand_core` | `0.10.1` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand_core | The Rand Project Developers |
| `rand_pcg` | `0.10.3` | `MIT OR Apache-2.0` | https://github.com/rust-random/rngs | The Rand Project Developers |
| `range-alloc` | `0.1.5` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/range-alloc | the gfx-rs Developers |
| `rapier3d` | `0.36.1` | `Apache-2.0` | https://github.com/dimforge/rapier | Sébastien Crozet <sebcrozet@dimforge.com> |
| `raw-cpuid` | `11.6.0` | `MIT` | https://github.com/gz/rust-cpuid | Gerd Zellweger <mail@gerdzellweger.com> |
| `raw-window-handle` | `0.6.2` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/rust-windowing/raw-window-handle | Osspial <osspial@gmail.com> |
| `raw-window-metal` | `1.1.0` | `MIT OR Apache-2.0` | https://github.com/rust-windowing/raw-window-metal | raw-window-metal |
| `rawpointer` | `0.2.1` | `MIT/Apache-2.0` | https://github.com/bluss/rawpointer/ | bluss |
| `rayon` | `1.12.0` | `MIT OR Apache-2.0` | https://github.com/rayon-rs/rayon | *(not specified in Cargo metadata)* |
| `rayon-core` | `1.13.0` | `MIT OR Apache-2.0` | https://github.com/rayon-rs/rayon | *(not specified in Cargo metadata)* |
| `read-fonts` | `0.46.0` | `MIT OR Apache-2.0` | https://github.com/googlefonts/fontations | read-fonts |
| `reborrow` | `0.5.5` | `MIT` | https://github.com/sarah-ek/reborrow/ | sarah <> |
| `redox_syscall` | `0.5.18` | `MIT` | https://gitlab.redox-os.org/redox-os/syscall | Jeremy Soller <jackpot51@gmail.com> |
| `regex` | `1.13.2` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex | The Rust Project Developers, Andrew Gallant <jamslam@gmail.com> |
| `regex-automata` | `0.4.19` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex | The Rust Project Developers, Andrew Gallant <jamslam@gmail.com> |
| `regex-lite` | `0.1.9` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex | The Rust Project Developers, Andrew Gallant <jamslam@gmail.com> |
| `regex-syntax` | `0.8.12` | `MIT OR Apache-2.0` | https://github.com/rust-lang/regex | The Rust Project Developers, Andrew Gallant <jamslam@gmail.com> |
| `rend` | `0.5.4` | `MIT` | https://github.com/djkoloski/rend | David Koloski <djkoloski@gmail.com> |
| `renderdoc-sys` | `1.1.0` | `MIT OR Apache-2.0` | https://github.com/ebkalderon/renderdoc-rs | Eyal Kalderon <ebkalderon@gmail.com> |
| `rfd` | `0.18.0` | `MIT` | https://github.com/PolyMeilex/rfd | Poly <marynczak.bartlomiej@gmail.com> |
| `ring` | `0.17.14` | `Apache-2.0 AND ISC` | https://github.com/briansmith/ring | — |
| `rkyv` | `0.8.18` | `MIT` | https://github.com/rkyv/rkyv | David Koloski <djkoloski@gmail.com> |
| `rkyv_derive` | `0.8.18` | `MIT` | https://github.com/rkyv/rkyv | David Koloski <djkoloski@gmail.com> |
| `robust` | `1.2.0` | `MIT OR Apache-2.0` | https://github.com/georust/robust | The Spade Developers, The GeoRust Developers |
| `rstar` | `0.13.1` | `MIT OR Apache-2.0` | https://github.com/georust/rstar | Stefan Altmayer <stoeoef@gmail.com>, The Georust Developers <mods@georust.org> |
| `rustc-hash` | `1.1.0` | `Apache-2.0/MIT` | https://github.com/rust-lang-nursery/rustc-hash | The Rust Project Developers |
| `rustc-hash` | `2.1.4` | `Apache-2.0 OR MIT` | https://github.com/rust-lang/rustc-hash | The Rust Project Developers |
| `rustc_version` | `0.4.1` | `MIT OR Apache-2.0` | https://github.com/djc/rustc-version-rs | *(not specified in Cargo metadata)* |
| `rustfft` | `6.4.1` | `MIT OR Apache-2.0` | https://github.com/ejmahler/RustFFT | Allen Welkie <allen.welkie at gmail>, Elliott Mahler <join.together at gmail> |
| `rustix` | `1.1.6` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/rustix | Dan Gohman <dev@sunfishcode.online>, Jakub Konka <kubkon@jakubkonka.com> |
| `rustls` | `0.23.49` | `Apache-2.0 OR ISC OR MIT` | https://github.com/rustls/rustls | — |
| `rustls-pki-types` | `1.16.0` | `MIT OR Apache-2.0` | https://github.com/rustls/pki-types | — |
| `rustls-webpki` | `0.103.17` | `ISC` | https://github.com/rustls/webpki | — |
| `rustversion` | `1.0.23` | `MIT OR Apache-2.0` | https://github.com/dtolnay/rustversion | David Tolnay <dtolnay@gmail.com> |
| `rusty-opus` | `1.2.2` | `BSD-3-Clause` | https://github.com/Remade-With-Rust/rusty-opus | Remade-With-Rust contributors |
| `rustybuzz` | `0.20.1` | `MIT` | https://github.com/harfbuzz/rustybuzz | Caleb Maclennan <caleb@alerque.com>, Laurenz Stampfl <laurenz.stampfl@gmail.com>, Yevhenii Reizner <razrfalcon@gmail.com> (+1 more) |
| `ruzstd` | `0.9.1` | `MIT` | https://github.com/KillingSpark/zstd-rs | Moritz Borcherding <moritz.borcherding@web.de> |
| `safe_arch` | `1.2.0` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/safe_arch | Lokathor <zefria@gmail.com> |
| `same-file` | `1.0.6` | `Unlicense/MIT` | https://github.com/BurntSushi/same-file | Andrew Gallant <jamslam@gmail.com> |
| `scopeguard` | `1.2.0` | `MIT OR Apache-2.0` | https://github.com/bluss/scopeguard | bluss |
| `self_cell` | `1.3.0` | `Apache-2.0 OR GPL-2.0-only` | https://github.com/Voultapher/self_cell | Lukas Bergdoll <lukas.bergdoll@gmail.com> |
| `semver` | `1.0.28` | `MIT OR Apache-2.0` | https://github.com/dtolnay/semver | David Tolnay <dtolnay@gmail.com> |
| `seq-macro` | `0.3.6` | `MIT OR Apache-2.0` | https://github.com/dtolnay/seq-macro | David Tolnay <dtolnay@gmail.com> |
| `serde` | `1.0.229` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde | Erick Tryzelaar <erick.tryzelaar@gmail.com>, David Tolnay <dtolnay@gmail.com> |
| `serde_core` | `1.0.229` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde | Erick Tryzelaar <erick.tryzelaar@gmail.com>, David Tolnay <dtolnay@gmail.com> |
| `serde_derive` | `1.0.229` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde | Erick Tryzelaar <erick.tryzelaar@gmail.com>, David Tolnay <dtolnay@gmail.com> |
| `serde_json` | `1.0.157` | `MIT OR Apache-2.0` | https://github.com/serde-rs/json | *(not specified in Cargo metadata)* |
| `serde_repr` | `0.1.21` | `MIT OR Apache-2.0` | https://github.com/dtolnay/serde-repr | David Tolnay <dtolnay@gmail.com> |
| `shlex` | `2.0.1` | `MIT OR Apache-2.0` | https://github.com/comex/rust-shlex | comex <comexk@gmail.com>, Fenhl <fenhl@fenhl.net>, Adrian Taylor <adetaylor@chromium.org> (+3 more) |
| `signal-hook-registry` | `1.4.9` | `MIT OR Apache-2.0` | https://github.com/vorner/signal-hook | Michal 'vorner' Vaner <vorner@vorner.cz>, Masaki Hara <ackie.h.gmai@gmail.com> |
| `simba` | `0.10.2` | `Apache-2.0` | https://github.com/dimforge/simba | sebcrozet <developer@crozet.re> |
| `simd-adler32` | `0.3.10` | `MIT` | https://github.com/mcountryman/simd-adler32 | Marvin Countryman <me@maar.vin> |
| `simdutf8` | `0.1.5` | `MIT OR Apache-2.0` | https://github.com/rusticstuff/simdutf8 | Hans Kratz <hans@appfour.com> |
| `siphasher` | `1.0.6` | `MIT OR Apache-2.0` | https://github.com/jedisct1/rust-siphash | Frank Denis <github@pureftpd.org> |
| `skrifa` | `0.49.0` | `MIT OR Apache-2.0` | https://github.com/googlefonts/fontations | skrifa |
| `slab` | `0.4.12` | `MIT` | https://github.com/tokio-rs/slab | Carl Lerche <me@carllerche.com> |
| `slotmap` | `1.1.1` | `Zlib` | https://github.com/orlp/slotmap | Orson Peters <orsonpeters@gmail.com> |
| `smallvec` | `1.16.6` | `MIT OR Apache-2.0` | https://github.com/smallvec/smallvec | The Servo Project Developers |
| `smawk` | `0.3.3` | `MIT` | https://github.com/mgeisler/smawk | Martin Geisler <martin@geisler.net> |
| `spade` | `2.15.1` | `MIT OR Apache-2.0` | https://github.com/Stoeoef/spade | Stefan Altmayer <stoeoef@gmail.com> |
| `spin` | `0.9.9` | `MIT` | https://github.com/mvdnes/spin-rs.git | Mathijs van de Nes <git@mathijs.vd-nes.nl>, John Ericson <git@JohnEricson.me>, Joshua Barretto <joshua.s.barretto@gmail.com> (+0 more) |
| `spirv` | `0.4.0+sdk-1.4.341.0` | `Apache-2.0` | https://github.com/gfx-rs/rspirv | Lei Zhang <antiagainst@gmail.com> |
| `stable_deref_trait` | `1.2.1` | `MIT OR Apache-2.0` | https://github.com/storyyeller/stable_deref_trait | Robert Grosse <n210241048576@gmail.com> |
| `static_assertions` | `1.1.0` | `MIT OR Apache-2.0` | https://github.com/nvzqz/static-assertions-rs | Nikolai Vazquez |
| `streaming-iterator` | `0.1.9` | `MIT OR Apache-2.0` | https://github.com/sfackler/streaming-iterator | Steven Fackler <sfackler@gmail.com> |
| `strength_reduce` | `0.2.4` | `MIT OR Apache-2.0` | http://github.com/ejmahler/strength_reduce | Elliott Mahler <join.together@gmail.com> |
| `string-interner` | `0.19.0` | `MIT/Apache-2.0` | https://github.com/robbepop/string-interner | Robbepop |
| `strum` | `0.28.0` | `MIT` | https://github.com/Peternator7/strum | Peter Glotfelty <peter.glotfelty@microsoft.com> |
| `strum_macros` | `0.28.0` | `MIT` | https://github.com/Peternator7/strum | Peter Glotfelty <peter.glotfelty@microsoft.com> |
| `subtle` | `2.6.1` | `BSD-3-Clause` | https://github.com/dalek-cryptography/subtle | Isis Lovecruft <isis@patternsinthevoid.net>, Henry de Valence <hdevalence@hdevalence.ca> |
| `symphonia` | `0.6.1` | `MPL-2.0` | https://github.com/pdeljanov/Symphonia/tree/a0fded45fa47152393f544ce1a65fa56c9b3a46a | Philip Deljanov <philip.deljanov@gmail.com> |
| `symphonia-bundle-flac` | `0.6.1` | `MPL-2.0` | https://github.com/pdeljanov/Symphonia/tree/a0fded45fa47152393f544ce1a65fa56c9b3a46a | Philip Deljanov <philip.deljanov@gmail.com> |
| `symphonia-bundle-mp3` | `0.6.1` | `MPL-2.0` | https://github.com/pdeljanov/Symphonia/tree/a0fded45fa47152393f544ce1a65fa56c9b3a46a | Philip Deljanov <philip.deljanov@gmail.com> |
| `symphonia-codec-vorbis` | `0.6.1` | `MPL-2.0` | https://github.com/pdeljanov/Symphonia/tree/a0fded45fa47152393f544ce1a65fa56c9b3a46a | Philip Deljanov <philip.deljanov@gmail.com> |
| `symphonia-common` | `0.6.1` | `MPL-2.0` | https://github.com/pdeljanov/Symphonia/tree/a0fded45fa47152393f544ce1a65fa56c9b3a46a | Philip Deljanov <philip.deljanov@gmail.com> |
| `symphonia-core` | `0.6.1` | `MPL-2.0` | https://github.com/pdeljanov/Symphonia/tree/a0fded45fa47152393f544ce1a65fa56c9b3a46a | Philip Deljanov <philip.deljanov@gmail.com> |
| `symphonia-format-ogg` | `0.6.1` | `MPL-2.0` | https://github.com/pdeljanov/Symphonia/tree/a0fded45fa47152393f544ce1a65fa56c9b3a46a | Philip Deljanov <philip.deljanov@gmail.com> |
| `symphonia-metadata` | `0.6.1` | `MPL-2.0` | https://github.com/pdeljanov/Symphonia/tree/a0fded45fa47152393f544ce1a65fa56c9b3a46a | Philip Deljanov <philip.deljanov@gmail.com> |
| `syn` | `1.0.109` | `MIT OR Apache-2.0` | https://github.com/dtolnay/syn | David Tolnay <dtolnay@gmail.com> |
| `syn` | `2.0.119` | `MIT OR Apache-2.0` | https://github.com/dtolnay/syn | David Tolnay <dtolnay@gmail.com> |
| `syn` | `3.0.10` | `MIT OR Apache-2.0` | https://github.com/dtolnay/syn | David Tolnay <dtolnay@gmail.com> |
| `synstructure` | `0.14.0` | `MIT` | https://github.com/mystor/synstructure | Nika Layzell <nika@thelayzells.com> |
| `sysctl` | `0.6.0` | `MIT` | https://github.com/johalun/sysctl-rs | Johannes Lundberg <johalun0@gmail.com>, Ivan Temchenko <ivan.temchenko@yandex.ua>, Fabian Freyer <fabian.freyer@physik.tu-berlin.de> (+0 more) |
| `taffy` | `0.17.0` | `MIT` | https://github.com/DioxusLabs/taffy | Alice Cecile <alice.i.cecile@gmail.com>, Johnathan Kelley <jkelleyrtp@gmail.com>, Nico Burns <nico@nicoburns.com> |
| `target-features` | `0.1.6` | `MIT OR Apache-2.0` | https://github.com/calebzulawski/target-features | Caleb Zulawski <caleb.zulawski@gmail.com> |
| `tempfile` | `3.27.0` | `MIT OR Apache-2.0` | https://github.com/Stebalien/tempfile | Steven Allen <steven@stebalien.com>, The Rust Project Developers, Ashley Mannix <ashleymannix@live.com.au> |
| `termcolor` | `1.4.1` | `Unlicense OR MIT` | https://github.com/BurntSushi/termcolor | Andrew Gallant <jamslam@gmail.com> |
| `textwrap` | `0.16.4` | `MIT` | https://github.com/mgeisler/textwrap | *(not specified in Cargo metadata)* |
| `thiserror` | `1.0.69` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror | David Tolnay <dtolnay@gmail.com> |
| `thiserror` | `2.0.21` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror | David Tolnay <dtolnay@gmail.com> |
| `thiserror-impl` | `1.0.69` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror | David Tolnay <dtolnay@gmail.com> |
| `thiserror-impl` | `2.0.21` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror | David Tolnay <dtolnay@gmail.com> |
| `tinyvec` | `1.13.3` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/tinyvec | Lokathor <zefria@gmail.com> |
| `tokio` | `1.54.1` | `MIT` | https://github.com/tokio-rs/tokio | Tokio Contributors <team@tokio.rs> |
| `toml_datetime` | `1.1.3+spec-1.1.0` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml | toml_datetime |
| `toml_edit` | `0.25.22+spec-1.1.0` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml | toml_edit |
| `toml_parser` | `1.1.7+spec-1.1.0` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml | toml_parser |
| `tracing` | `0.1.45` | `MIT` | https://github.com/tokio-rs/tracing | Eliza Weisman <eliza@buoyant.io>, Tokio Contributors <team@tokio.rs> |
| `tracing-attributes` | `0.1.32` | `MIT` | https://github.com/tokio-rs/tracing | Tokio Contributors <team@tokio.rs>, Eliza Weisman <eliza@buoyant.io>, David Barsky <dbarsky@amazon.com> |
| `tracing-core` | `0.1.37` | `MIT` | https://github.com/tokio-rs/tracing | Tokio Contributors <team@tokio.rs> |
| `transpose` | `0.2.3` | `MIT OR Apache-2.0` | https://github.com/ejmahler/transpose | Elliott Mahler <join.together@gmail.com> |
| `tree-sitter` | `0.27.2` | `MIT` | https://github.com/tree-sitter/tree-sitter | Max Brunsfeld <maxbrunsfeld@gmail.com>, Amaan Qureshi <amaanq12@gmail.com> |
| `tree-sitter-json` | `0.24.8` | `MIT` | https://github.com/tree-sitter/tree-sitter-json | Max Brunsfeld <maxbrunsfeld@gmail.com>, Amaan Qureshi <amaanq12@gmail.com> |
| `tree-sitter-language` | `0.1.9` | `MIT` | https://github.com/tree-sitter/tree-sitter | Max Brunsfeld <maxbrunsfeld@gmail.com>, Amaan Qureshi <amaanq12@gmail.com> |
| `tree-sitter-python` | `0.25.0` | `MIT` | https://github.com/tree-sitter/tree-sitter-python | Max Brunsfeld <maxbrunsfeld@gmail.com>, Amaan Qureshi <amaanq12@gmail.com> |
| `tree-sitter-rust` | `0.24.2` | `MIT` | https://github.com/tree-sitter/tree-sitter-rust | Max Brunsfeld <maxbrunsfeld@gmail.com>, Amaan Qureshi <amaanq12@gmail.com> |
| `ttf-parser` | `0.25.1` | `MIT OR Apache-2.0` | https://github.com/harfbuzz/ttf-parser | Caleb Maclennan <caleb@alerque.com>, Laurenz Stampfl <laurenz.stampfl@gmail.com>, Yevhenii Reizner <razrfalcon@gmail.com> (+1 more) |
| `twox-hash` | `2.1.5` | `MIT` | https://github.com/shepmaster/twox-hash | Jake Goulding <jake.goulding@gmail.com> |
| `type-map` | `0.5.1` | `MIT/Apache-2.0` | https://github.com/kardeiz/type-map | Jacob Brown <kardeiz@gmail.com> |
| `typed-path` | `0.13.0` | `MIT OR Apache-2.0` | https://github.com/chipsenkbeil/typed-path | Chip Senkbeil <chip@senkbeil.org> |
| `typenum` | `1.20.1` | `MIT OR Apache-2.0` | https://github.com/paholg/typenum | *(not specified in Cargo metadata)* |
| `uds_windows` | `1.2.1` | `MIT` | https://github.com/haraldh/rust_uds_windows | Azure IoT Edge Devs, Harald Hoyer <harald@redhat.com> |
| `ufbx` | `0.11.8` | `MIT OR Unlicense` | https://github.com/ufbx/ufbx-rust | bqqbarbhg <bqqbarbhg@gmail.com> |
| `unicode-bidi` | `0.3.18` | `MIT OR Apache-2.0` | https://github.com/servo/unicode-bidi | The Servo Project Developers |
| `unicode-bidi-mirroring` | `0.4.0` | `MIT/Apache-2.0` | https://github.com/RazrFalcon/unicode-bidi-mirroring | Yevhenii Reizner <razrfalcon@gmail.com> |
| `unicode-ccc` | `0.4.0` | `MIT/Apache-2.0` | https://github.com/RazrFalcon/unicode-ccc | Yevhenii Reizner <razrfalcon@gmail.com> |
| `unicode-general-category` | `1.1.0` | `Apache-2.0` | https://github.com/yeslogic/unicode-general-category | YesLogic Pty. Ltd. <info@yeslogic.com> |
| `unicode-ident` | `1.0.27` | `(MIT OR Apache-2.0) AND Unicode-3.0` | https://github.com/dtolnay/unicode-ident | David Tolnay <dtolnay@gmail.com> |
| `unicode-properties` | `0.1.5` | `(MIT OR Apache-2.0) AND Unicode-3.0` | https://github.com/unicode-rs/unicode-properties | Charles Lew <crlf0710@gmail.com>, Manish Goregaokar <manishsmail@gmail.com> |
| `unicode-script` | `0.5.9` | `MIT OR Apache-2.0` | https://github.com/unicode-rs/unicode-script | Manish Goregaokar <manishsmail@gmail.com> |
| `unicode-segmentation` | `1.14.0` | `MIT OR Apache-2.0` | https://github.com/unicode-rs/unicode-segmentation | kwantam <kwantam@gmail.com>, Manish Goregaokar <manishsmail@gmail.com> |
| `unicode-width` | `0.2.3` | `MIT OR Apache-2.0` | https://github.com/unicode-rs/unicode-width | kwantam <kwantam@gmail.com>, Manish Goregaokar <manishsmail@gmail.com> |
| `untrusted` | `0.9.0` | `ISC` | https://github.com/briansmith/untrusted | Brian Smith <brian@briansmith.org> |
| `urlencoding` | `2.1.3` | `MIT` | https://github.com/kornelski/rust_urlencoding | Kornel <kornel@geekhood.net>, Bertram Truong <b@bertramtruong.com> |
| `uuid` | `1.29.3` | `Apache-2.0 OR MIT` | https://github.com/uuid-rs/uuid | *(not specified in Cargo metadata)* |
| `vello_common` | `0.4.0` | `Apache-2.0 OR MIT` | https://github.com/linebender/vello | vello_common |
| `vello_cpu` | `0.4.0` | `Apache-2.0 OR MIT` | https://github.com/linebender/vello | vello_cpu |
| `version_check` | `0.9.5` | `MIT/Apache-2.0` | https://github.com/SergioBenitez/version_check | Sergio Benitez <sb@sergio.bz> |
| `walkdir` | `2.5.1` | `Unlicense/MIT` | https://github.com/BurntSushi/walkdir | Andrew Gallant <jamslam@gmail.com> |
| `wasi` | `0.11.1+wasi-snapshot-preview1` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | https://github.com/bytecodealliance/wasi | The Cranelift Project Developers |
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
| `wayland-sys` | `0.31.11` | `MIT` | https://github.com/smithay/wayland-rs | Elinor Berger <elinor@safaradeg.net> |
| `web-sys` | `0.3.107` | `MIT OR Apache-2.0` | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/web-sys | The wasm-bindgen Developers |
| `web-time` | `1.1.0` | `MIT OR Apache-2.0` | https://github.com/daxpedda/web-time | web-time |
| `wgpu` | `30.0.2` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wgpu-core` | `30.0.2` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wgpu-core-deps-apple` | `30.0.2` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wgpu-core-deps-emscripten` | `30.0.2` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wgpu-core-deps-windows-linux-android` | `30.0.2` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wgpu-hal` | `30.0.2` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wgpu-naga-bridge` | `30.0.2` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wgpu-types` | `30.0.2` | `MIT OR Apache-2.0` | https://github.com/gfx-rs/wgpu | gfx-rs developers |
| `wide` | `1.7.1` | `Zlib OR Apache-2.0 OR MIT` | https://github.com/Lokathor/wide | Lokathor <zefria@gmail.com> |
| `winapi-util` | `0.1.11` | `Unlicense OR MIT` | https://github.com/BurntSushi/winapi-util | Andrew Gallant <jamslam@gmail.com> |
| `windows` | `0.62.2` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows |
| `windows-collections` | `0.3.2` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-collections |
| `windows-core` | `0.62.2` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-core |
| `windows-future` | `0.3.2` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-future |
| `windows-implement` | `0.60.2` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-implement |
| `windows-interface` | `0.59.3` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-interface |
| `windows-link` | `0.101.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-link |
| `windows-link` | `0.2.1` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | *(not specified in Cargo metadata)* |
| `windows-numerics` | `0.3.1` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-numerics |
| `windows-result` | `0.4.1` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-result |
| `windows-strings` | `0.5.1` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-strings |
| `windows-sys` | `0.101.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-sys |
| `windows-sys` | `0.52.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows-sys` | `0.59.0` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows-sys` | `0.61.2` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | *(not specified in Cargo metadata)* |
| `windows-targets` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows-threading` | `0.2.1` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | windows-threading |
| `windows_aarch64_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_aarch64_msvc` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_i686_gnu` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_i686_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_i686_msvc` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_x86_64_gnu` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_x86_64_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `windows_x86_64_msvc` | `0.52.6` | `MIT OR Apache-2.0` | https://github.com/microsoft/windows-rs | Microsoft |
| `winnow` | `1.0.5` | `MIT` | https://github.com/winnow-rs/winnow | winnow |
| `xml-rs` | `0.8.29` | `MIT` | https://github.com/kornelski/xml-rs | Vladimir Matveev <vmatveev@citrine.cc> |
| `yoke` | `0.8.4` | `Unicode-3.0` | https://github.com/unicode-org/icu4x | Manish Goregaokar <manishsmail@gmail.com> |
| `yoke-derive` | `0.8.4` | `Unicode-3.0` | https://github.com/unicode-org/icu4x | Manish Goregaokar <manishsmail@gmail.com> |
| `zbus` | `5.19.0` | `MIT` | https://github.com/z-galaxy/zbus/ | Zeeshan Ali Khan <zeeshanak@gnome.org> |
| `zbus-lockstep` | `0.5.2` | `MIT` | https://github.com/luukvanderduim/zbus-lockstep | Luuk van der Duim <luukvanderduim@gmail.com>, Tait Hoyem<tait@tait.tech> |
| `zbus-lockstep-macros` | `0.5.2` | `MIT` | https://github.com/luukvanderduim/zbus-lockstep | Luuk van der Duim <luukvanderduim@gmail.com> |
| `zbus_macros` | `5.19.0` | `MIT` | https://github.com/z-galaxy/zbus/ | Marc-André Lureau <marcandre.lureau@redhat.com>, Zeeshan Ali Khan <zeeshanak@gnome.org> |
| `zbus_names` | `4.3.5` | `MIT` | https://github.com/z-galaxy/zbus/ | Zeeshan Ali Khan <zeeshanak@gnome.org> |
| `zbus_xml` | `5.2.1` | `MIT` | https://github.com/z-galaxy/zbus/ | Zeeshan Ali Khan <zeeshanak@gnome.org> |
| `zcheapstr` | `1.4.0` | `MIT` | https://github.com/z-galaxy/zcheapstr/ | Zeeshan Ali Khan <zeeshanak@gnome.org> |
| `zerocopy` | `0.8.66` | `BSD-2-Clause OR Apache-2.0 OR MIT` | https://github.com/google/zerocopy | *(not specified in Cargo metadata)* |
| `zerocopy-derive` | `0.8.66` | `BSD-2-Clause OR Apache-2.0 OR MIT` | https://github.com/google/zerocopy | *(not specified in Cargo metadata)* |
| `zerofrom` | `0.1.8` | `Unicode-3.0` | https://github.com/unicode-org/icu4x | The ICU4X Project Developers |
| `zerofrom-derive` | `0.1.8` | `Unicode-3.0` | https://github.com/unicode-org/icu4x | Manish Goregaokar <manishsmail@gmail.com> |
| `zeroize` | `1.9.2` | `Apache-2.0 OR MIT` | https://github.com/RustCrypto/utils | The RustCrypto Project Developers |
| `zeroize_derive` | `1.5.0` | `Apache-2.0 OR MIT` | https://github.com/RustCrypto/utils | The RustCrypto Project Developers |
| `zip` | `9.9.0` | `MIT` | https://github.com/zip-rs/zip2 | Mathijs van de Nes <git@mathijs.vd-nes.nl>, Marli Frost <marli@frost.red>, Ryan Levick <ryan.levick@gmail.com> (+1 more) |
| `zlib-rs` | `0.6.9` | `Zlib` | https://github.com/trifectatechfoundation/zlib-rs | *(not specified in Cargo metadata)* |
| `zmij` | `1.0.23` | `MIT` | https://github.com/dtolnay/zmij | David Tolnay <dtolnay@gmail.com> |
| `zopfli` | `0.8.4` | `Apache-2.0` | https://github.com/zopfli-rs/zopfli | *(not specified in Cargo metadata)* |
| `zune-core` | `0.4.12` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/etemesi254/zune-image/tree/dev/zune-core | *(not specified in Cargo metadata)* |
| `zune-inflate` | `0.2.54` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/etemesi254/zune-image/tree/main/zune-inflate | *(not specified in Cargo metadata)* |
| `zune-jpeg` | `0.4.21` | `MIT OR Apache-2.0 OR Zlib` | https://github.com/etemesi254/zune-image/tree/dev/crates/zune-jpeg | caleb <etemesicaleb@gmail.com> |
| `zvariant` | `5.15.1` | `MIT` | https://github.com/z-galaxy/zbus/ | Zeeshan Ali Khan <zeeshanak@gnome.org> |
| `zvariant_derive` | `5.15.1` | `MIT` | https://github.com/z-galaxy/zbus/ | Zeeshan Ali Khan <zeeshanak@gnome.org> |
| `zvariant_utils` | `4.2.0` | `MIT` | https://github.com/z-galaxy/zbus/ | Zeeshan Ali Khan <zeeshanak@gnome.org>, turbocooler <turbocooler@cocaine.ninja> |

### Only in Builds with the Feature `tracy`

`core/profiler` uses these two behind a feature that is off by default, so they are not among the packages
above and not in a program built without it.

| Crate | Version | SPDX License | Repository / Source | Authors |
|---|---|---|---|---|
| `tracy-client` | `0.19.1` | `MIT OR Apache-2.0` | https://github.com/nagisa/rust_tracy_client | Simonas Kazlauskas <tracy-client@kazlauskas.me> |
| `tracy-client-sys` | `0.31.0` | `(MIT OR Apache-2.0) AND BSD-3-Clause` | https://github.com/nagisa/rust_tracy_client | Simonas Kazlauskas <tracy-client-sys@kazlauskas.me> |

Inside of the second one are the client of Tracy `0.15.0` (BSD-3-Clause, below) and what that brings along:

| Library | SPDX License | Copyright |
|---|---|---|
| libbacktrace | `BSD-3-Clause` | Free Software Foundation, Inc.; written by Ian Lance Taylor |
| LZ4 | `BSD-2-Clause` | Yann Collet |
| concurrentqueue | `BSD-2-Clause` | Cameron Desrochers |
| SPSCQueue | `MIT` | Erik Rigtorp |
| rpmalloc | public domain | Mattias Jansson |

```
Tracy Profiler (https://github.com/wolfpld/tracy) is licensed under the
3-clause BSD license.

Copyright (c) 2017-2026, Bartosz Taudul <wolf@nereid.pl>
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:
    * Redistributions of source code must retain the above copyright
      notice, this list of conditions and the following disclaimer.
    * Redistributions in binary form must reproduce the above copyright
      notice, this list of conditions and the following disclaimer in the
      documentation and/or other materials provided with the distribution.
    * Neither the name of the <organization> nor the
      names of its contributors may be used to endorse or promote products
      derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL <COPYRIGHT HOLDER> BE LIABLE FOR ANY
DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND
ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

---

### Code that follows others

`platform/bodies`, our own rigid-body engine, is written in Rust and follows these in many places. Each file names the one it follows; none of them is linked. How `core/mesh-kernel` finds out how far two convex shapes are apart (`src/convex.rs`) follows Box3D, too.

- [Box3D](https://github.com/erincatto/box3d), commit `804557eb957ae77454c33f09b34a23bd4ffb0708`, MIT, Copyright (c) 2026 Erin Catto
- [Jolt Physics](https://github.com/jrouwe/JoltPhysics), 5.7.0, MIT, Copyright 2021 Jorrit Rouwe
- [Parry](https://github.com/dimforge/parry), Apache-2.0 (section 5), Copyright 2020 Sébastien Crozet

Three of its searches for the closest points are methods from a book, which `src/distance.rs` and `src/surface/triangle.rs` name:

- Christer Ericson, "Real-Time Collision Detection", Morgan Kaufmann, 2005, ISBN 1-55860-732-3: the closest points of a triangle (5.1.5), of a tetrahedron (5.1.6) and between two lines (5.1.9). They are written in Rust after what the book says there; the first keeps the names that its numbers have in the book.

`platform/navigation` cuts ground into columns and follows the outline of a region as [Recast](https://github.com/recastnavigation/recastnavigation) does (zlib licence, Copyright (c) 2009 Mikko Mononen); `src/field.rs` and `src/outline.rs` say so. It is written anew in Rust and not linked.

The MIT licence of the first two:

> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.

`domains/render/path-tracer/src/tree.rs` and `tree_build.rs`, our own tree for tracing rays, are written in Rust and follow in some places [Embree](https://github.com/RenderKit/embree), 4.5.0, Apache-2.0 (section 5), Copyright 2009-2021 Intel Corporation. The files say in which.

`platform/mediaio/src/clean_net.rs`, our own net that cleans noise out of film pictures, follows papers and no code: Bako and others 2017 and Vogels and others 2018 for what the net says, Lavin and Gray 2016 for how `clean_sums.rs` adds it up. It learned from pictures of our own tracer alone, with [PyTorch](https://github.com/pytorch/pytorch) (BSD-3-Clause), which is no part of Forge.

`domains/render/path-tracer/tests/film/judge.rs`, which says how different two pictures look, is `src/cpp/FLIP.h` of [FLIP](https://github.com/NVlabs/flip) written again in Rust. Only tests and measurements use it:

```text
BSD 3-Clause License

Copyright (c) 2020-2025, NVIDIA CORPORATION & AFFILIATES. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
this list of conditions and the following disclaimer in the documentation
and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

---

## 2. Native C/C++ SDK & Runtime Dependencies (`shared/native/`)

All native C/C++ dependencies follow ADR 0003 Option B2 / ADR 0005 (**zero GPL linkage**: permissive static/header/dynamic or unmodified dynamic LGPL only; license files staged in `shared/native/`).

### Top-Level Native Bundles (10 Packages)

| Bundle ID | Version | SPDX License | Linkage | Staged Path | SHA-256 (or Component Bundle Digest) | License Files |
|---|---|---|---|---|---|---|
| `ffmpeg-lgpl` | `9.1-15-gf808c539ae` | `LGPL-3.0-or-later` | `dynamic-lgpl` | `shared/native/ffmpeg-lgpl-9.1` | `72de42f51f1010389e26b61e3691c322a8c04350065fabe1e8a26496e114c95d` | `LICENSE.txt` |
| `clap` | `1.2.11` | `MIT` | `header-only` | `shared/native/clap-1.2.11` | `3dd17eb9f85b6746a848ffb1876ca69d1895a7cdf7a701ab3bf9a516acd8aa65` | `LICENSE` |
| `lldb-dap` | `23.1.7-llvm-mingw-20261202` | `Apache-2.0-with-LLVM-exception` | `tool-process` | `shared/native/lldb-dap-23.1.7` | `89853ceeae5863c9e69b13576d0da910b586aff5b250a3a4c2951cd71b497158` | `LICENSE.TXT` |
| `opencolorio` | `2.6.0-3-clang64` | `BSD-3-Clause` | `dynamic-permissive` | `shared/native/opencolorio-2.6.0` | `6e36eb6048d687180dbcd58a7010777969abb1cd7c55b3affdcf6cc1b805d7b8 (12 components)` | `clang64/share/licenses/opencolorio/LICENSE`, `clang64/share/licenses/expat/COPYING`, `clang64/share/licenses/imath/LICENSE.md`, `clang64/share/licenses/yaml-cpp/LICENSE`, `clang64/share/licenses/minizip-ng/LICENSE`, `clang64/share/licenses/zlib/LICENSE`, `clang64/share/licenses/bzip2/LICENSE`, `clang64/share/licenses/xz/COPYING.0BSD`, `clang64/share/licenses/zstd/LICENSE`, `clang64/share/licenses/openssl/LICENSE`, `clang64/share/licenses/libc++-runtime/LICENSE`, `clang64/share/licenses/libunwind/LICENSE` |
| `occt` | `8.0.2-novtk` | `LGPL-2.1-only` | `dynamic-lgpl` | `shared/native/occt-8.0.2` | `9163485953f8b3b0ae98361f49821f0f648187bc8a202d1f5232c4a35cf68430 (19 components)` | `Library/share/doc/opencascade/LICENSE_LGPL_21.txt`, `Library/share/doc/opencascade/OCCT_LGPL_EXCEPTION.txt`, `licenses/freeimage/license-fi.txt`, `licenses/freetype/docs/FTL.TXT`, `licenses/libraw/libraw/LICENSE.LGPL`, `licenses/liblzma/COPYING.0BSD` |
| `proj-gdal` | `9.9.0-3.13.3` | `LGPL-2.1-only` | `dynamic-lgpl` | `shared/native/proj-gdal-3.13.3` | `9d728352761dc235e45ad08f4943b625ebd33802d12062169a0e78b8e090d5a6 (37 components)` | `Library/share/doc/proj/COPYING`, `Library/share/gdal/LICENSE.TXT`, `licenses/geos/COPYING`, `licenses/libiconv/COPYING.LIB`, `licenses/liblzma/COPYING.0BSD` |
| `openusd-fixtures` (optional test data, never shipped) | `Kitchen_set` | `Pixar-USD-Kitchen-Asset-EULA-NonCommercial` | `header-only` | `shared/native/openusd-fixtures` | `5ebb2de6bce973af9ab96da362ad2e7732337062acf3a4b8e782d076aec1625f` | `LICENSE.txt` |
| `openusd-native` | `26.08-py313` | `TOST-1.0 AND Apache-2.0 AND MIT AND BSD-2-Clause AND BSD-3-Clause AND JSON AND BSL-1.0` | `dynamic-permissive` | `shared/native/openusd-26.08` | `72ba0c0f2999cb8a09cfd9990dd837e1126db84e985e8be51b2ed07616d9cea9 (8 components)` | `licenses/openusd/LICENSE.txt`, `licenses/tbb/LICENSE.txt`, `licenses/tbb/third-party-programs.txt`, `licenses/tbb-devel/LICENSE.txt`, `licenses/libmaterialx/LICENSE.txt`, `licenses/libmaterialx/THIRD-PARTY.md`, `info/licenses/LICENSE.txt`, `licenses/libhwloc/COPYING`, `licenses/python/LICENSE`, `licenses/libzlib/LICENSE` |
| `oidn` | `2.5.1` | `Apache-2.0` | `dynamic-permissive` | `shared/native/oidn-2.5.1` | `f11f91bc072a5e3a564515724cb72ab8fcfbc445c84a84c197ff9b16cc01396f` | `doc/LICENSE.txt`, `doc/third-party-programs.txt` |

### Vendored C++ Sources

Unmodified, compiled into `platform/clip-pack` and `platform/script-check`. Their licence texts are
next to them.

| Library | Version | SPDX License | Copyright | Repository | Path |
|---|---|---|---|---|---|
| Animation Compression Library | `2.2.0` | `MIT` | 2017 Nicholas Frechette & Animation Compression Library contributors | https://github.com/nfrechette/acl | `platform/clip-pack/vendor/acl` |
| Realtime Math | `2.4.0` | `MIT` | 2018 Nicholas Frechette | https://github.com/nfrechette/rtm | `platform/clip-pack/vendor/rtm` |
| Luau | `0.748` | `MIT` | 2019-2024 Roblox Corporation; 1994-2019 Lua.org, PUC-Rio | https://github.com/luau-lang/luau | `platform/script-check/vendor/luau` |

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
| Khronos `MeshoptCubeTest` (glTF and its two buffers) | `projects/forge/core/scene/tests/fixtures/gltf/meshopt/` | `CC0-1.0` | Arseny Kapoulkine, 2025 (`KhronosGroup/glTF-Sample-Assets`), unchanged, without its pictures |
| OpenUSD `Kitchen_set` | `shared/native/openusd-fixtures/` (outside git) | `Pixar-USD-Kitchen-Asset-EULA-NonCommercial` (not an SPDX license) | Pixar USD Kitchen Asset (`https://openusd.org/files/Kitchen_set.zip`), under its own EULA in `LICENSE.txt`: personal, non-commercial USD testing only, no redistribution |
| Inter 4.1 (`Inter-Regular`, `Inter-Medium`, `Inter-SemiBold`) | `projects/forge/platform/ui/assets/fonts/` | `OFL-1.1` | Copyright 2016 The Inter Project Authors, https://github.com/rsms/inter; unmodified, licence in `Inter-OFL.txt` (`SHA-256: 40d692fce188e4471e2b3cba937be967878f631ad3ebbbdcd587687c7ebe0c82`, `97ad806f526e41546d46365bb3a393145f75b7b1568913db74549ad8b8dba872`, `78a843fade9d4612a5567302fb595b56976eb5fcebf4fea5a5912d638bafcde3`) |
| JetBrains Mono 2.304 without ligatures (`JetBrainsMonoNL-Regular`) | `projects/forge/platform/ui/assets/fonts/` | `OFL-1.1` | Copyright 2020 The JetBrains Mono Project Authors, https://github.com/JetBrains/JetBrainsMono release `v2.304`; unmodified, licence in `JetBrainsMono-OFL.txt` (`SHA-256: fb3b2575d7b0657359707993288f12a7360344d39387bb26050e276d61f6bd2a`) |
| Synthetic Test Fonts (`ForgeLatin`, `ForgeLatinBold`, `ForgeArabic`, `ForgeHebrew`, `ForgeDevanagari`) | `projects/forge/platform/text/tests/fonts/*.ttf` | `CC0-1.0 / MIT / Apache-2.0` | Project-authored OpenType/TrueType fixtures generated deterministically by `tests/common/sfnt_builder.rs` |
| Sounds of the key-and-door example game | `projects/forge/platform/game-script/examples/key_and_door/sounds/` | Same as the project | Project-authored sine tones |
| Models of the key-and-door example game | `projects/forge/platform/game-script/examples/key_and_door/models/` | Same as the project | Project-authored, written by `make_models.py` in the same example |
| Workers of the Foundry example game, `worker_1.glb` to `worker_4.glb` | `projects/forge/domains/game/game-runtime/examples/foundry/models/` | `MIT` | Derived from the Microsoft Rocketbox avatar library, Copyright (c) 2020 Microsoft (https://github.com/microsoft/Microsoft-Rocketbox); licence in `Rocketbox-MIT.txt` beside them, changes in `ASSETS.md` |
| Scanned trees, leaves, bark, ground, stones, dead wood and small plants of the wood example, `scans/`, the ground in `materials/pictures/` and the plants in `models/` | `projects/forge/domains/game/game-runtime/examples/wood/` | `CC0-1.0` | Derived from scans of ambientCG (https://ambientcg.com) and Poly Haven (https://polyhaven.com); names and changes in `ASSETS.md` in the same folder |
| Tools, barrels, crates, furniture and other things in `props/` of the Foundry, Night Watch and wood examples, and `litter.glb` and `sticks.glb` of Night Watch | `projects/forge/domains/game/game-runtime/examples/` | `CC0-1.0` | Derived from Poly Haven (https://polyhaven.com), and from the scans of the wood example; names and changes in the `ASSETS.md` of each example |
| Watchmen and thief of the Night Watch example, `guard.glb` and `burglar.glb` | `projects/forge/domains/game/game-runtime/examples/night_watch/models/` | `MIT` | Derived from the Microsoft Rocketbox avatar library, Copyright (c) 2020 Microsoft (https://github.com/microsoft/Microsoft-Rocketbox); licence in `Rocketbox-MIT.txt` beside them, changes in `ASSETS.md` of the example |
| People and their movements in the Ferry example, `people/*.glb` | `projects/forge/domains/game/game-runtime/examples/ferry/people/` | `MIT` | Derived from the Microsoft Rocketbox avatar library, Copyright (c) 2020 Microsoft (https://github.com/microsoft/Microsoft-Rocketbox); licence in `Rocketbox-MIT.txt` beside them, changes in `ASSETS.md` of the example |
| Lettering of the Ferry example, `Limelight-Regular.ttf` | `projects/forge/domains/game/game-runtime/examples/ferry/fonts/` | `OFL-1.1` | Copyright (c) 2011 Sorkin Type Co (https://github.com/google/fonts/tree/main/ofl/limelight), unchanged; licence in `Limelight-OFL.txt` beside it |
| Scanned things, plants and ground of the Ferry example, `scans/`, `textures/`, `turf_ground` and `path_ground` in `materials/`, and the plants in `models/` | `projects/forge/domains/game/game-runtime/examples/ferry/` | `CC0-1.0` | Scans of Poly Haven (https://polyhaven.com), unchanged but for the rock, which is saved smaller, and copies from the wood example; names in `ASSETS.md` in the same folder |
| Face of the moon, `moon.gray` | `projects/forge/platform/gpu/assets/` | Work of the US government, credited as NASA asks | Derived from the CGI Moon Kit, NASA's Scientific Visualization Studio, LROC colour map (https://svs.gsfc.nasa.gov/4720): the near side from far away, 128 texels wide, brightness only |
| Pictures, sounds and dust of the ready-made materials | `projects/forge/platform/materials/ready/`, and copies in the `materials/` folders of example games | Same as the project | Project-authored, computed by `make_pictures.py`, `make_sounds.py` and `make_materials.py` in the same folder |
| Headphone measurements `sadie2_d2_kemar_48k.hrtf` | `projects/forge/platform/game-audio/data/hrtf/` | `Apache-2.0` | Derived from the SADIE II Database v2-2, subject D2, Copyright 2018 University of York (https://zenodo.org/records/12092466); source hashes and steps in `PROVENANCE.md` beside the file |
| Plural rules and language data `plurals.txt`, `languages.txt`, `plural_samples.txt` | `projects/forge/platform/words/data/`, `projects/forge/platform/words/tests/` | `Unicode-3.0` | Derived from the Unicode CLDR 48.0.0 by `make.py` beside them, Copyright 2004-2025 Unicode, Inc. (https://cldr.unicode.org); licence below |
| Test font `scripts.ttf` | `projects/forge/platform/text/tests/fonts/` | Same as the project | Project-authored boxes, written by `make_scripts.py` beside it |
| Vector2D Conformance Suite PNGs | `projects/forge/platform/vector2d/tests/suite/` | `MIT / Apache-2.0` | Self-authored Broadsword / Forge conformance suite |

### Verbatim `platform/words/data/UNICODE-LICENSE.txt`

```
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 2004-2025 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.

SPDX-License-Identifier: Unicode-3.0
```

---

## 5. Apache License, Version 2.0 (Full Text)

The following full Apache License 2.0 text applies to all Apache-2.0 licensed crates, native components (`oidn`, `opencolorio` OpenSSL, `openusd` TBB/MaterialX, `proj-gdal` lerc/xerces-c), and embedded NeDO weights (`zhojyu/nedo`, `jethac/nedo-strix`):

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
