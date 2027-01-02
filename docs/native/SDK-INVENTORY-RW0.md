# RW0 Native SDK Inventory (Linux Measurements & Repo-Only Windows Facts)

**Lane:** RW0 · SDKs · I3 → V1/C1/Z2 (`REPLACEMENT-PLAN.md`)  
**Baseline commit:** `5d990b66` (`origin/linux/w39/join`)  
**Audit date:** 2027-01-02  
**Scope:** Read-only empirical inventory of the staged native SDKs on Linux x86\_64 under `/home/theobeast/.local/share/broadsword-sdk` and `/home/theobeast/.cache/bs-native-wave0`, reconciled against `native/manifest.toml`, `THIRD_PARTY_NOTICES.md`, workflow files, and C-ABI bridge builders. **No production switch and no modifications to staged SDKs, source code, Cargo files, manifests, or workflows.**

> **Platform measurement boundary:** All binary, ELF (`readelf -d`, `ldd`), symbol (`nm`, `strings`), CLI (`-buildconf`, `--version`), and on-disk license-file checks below were executed on **Linux x86\_64 only**. Every **Windows** statement in this document is derived strictly from repository files (`native/manifest.toml`, `.github/workflows/ci.yml`, `.github/workflows/nightly-full-suite.yml`, `THIRD_PARTY_NOTICES.md`, `platform/mediaio/docs/DEPENDENCIES.md`, and `*/native/build_bridge.py`). No Windows binaries were inspected or executed on this host.

---

## 1. Executive Summary & RW0 Priority Checks

### 1.1 Answers to the Three Specific RW0 Questions

| Question | Linux Measured Finding | Evidence |
|---|---|---|
| **Does Linux GDAL load `libgeos_c`?** | **Yes (direct `DT_NEEDED` + transitive `libgeos`).** | `libgdal.so.39.3.13.3` was built with `-DGDAL_USE_GEOS=ON`. `readelf -d` shows direct `NEEDED: [libgeos_c.so.1]`; `ldd` resolves `libgeos_c.so.1` → `libgeos.so.3.14.1` (LGPL-2.1-only) inside the SDK. Deleting GEOS files without rebuilding GDAL with `-DGDAL_USE_GEOS=OFF` will break `libgdal.so.39` loading. |
| **Does Linux OCCT pull FreeImage or fontconfig?** | **FreeImage: No. Fontconfig: Yes (even via the headless STEP bridge).** | Linux OCCT was built with `-DUSE_FREEIMAGE=OFF` (`OpenCASCADE_WITH_FREEIMAGE OFF`): zero FreeImage libraries or `NEEDED` entries exist across all 63 Linux ELFs. However, `-DUSE_FREETYPE=ON` causes `libTKService.so.8.0.2` to directly `NEEDED` `libfontconfig.so.1`, `libfreetype.so.6`, and host `libX11.so.6`. Forge's 18-lib bridge (`libocct_c_bridge.so`) transitively loads all of them via `libTKDESTEP.so.8.0 → libTKXCAF.so.8.0 → libTKService.so.8.0`. |
| **What JSON parser does Linux OpenUSD bundle (`RapidJSON` / `JSON_checker`)?** | **Internal `RapidJSON` (MIT) in `libusd_js.so`; `JSON_checker` is NOT present in staged binaries or headers.** | `nm -DC` and `strings` on `libusd_js.so` confirm `pxr::rapidjson::*` symbols (`GenericReader`, `GenericDocument`, `Writer`, `PrettyWriter`). RapidJSON headers are private (not installed under `include/pxr/base/js/`; PEGTL's `include/pxr/base/pegtl/pegtl/contrib/json.hpp` is also present). Zero files or symbols matching `jsonchecker` / `JSON_checker` exist anywhere in the staged Linux SDK; the only occurrences of `JSON_checker` and `"The Software shall be used for Good, not Evil."` are verbatim text inside `share/licenses/openusd/LICENSE.txt` (lines 183–233), which quotes RapidJSON's upstream license note stating that excluding `bin/jsonchecker/` avoids the JSON license. |

### 1.2 Staging Layout Relationship (Linux)

Two read-only roots were inspected:

1. **SDK build prefixes:** `/home/theobeast/.local/share/broadsword-sdk/<install_prefix>` — source-built or archive-staged Linux prefixes containing `build-receipt.json` (built 2026-12-16 / 2026-12-17 with `gcc 15.2.0`, `cmake 4.2.3`, `ninja 1.13.1`, kernel `7.0.0-48-generic`).
2. **Wave-0 stage cache:** `/home/theobeast/.cache/bs-native-wave0/<rel_dir_leaf>` — hardlinked mirror of the corresponding `broadsword-sdk` prefix (0 byte-size differences across all mirrored packages) plus `.broadsword-linux-stage.json` and compiled Linux C-ABI bridges under `bridges/{occt,opencolorio,openusd-native}/`.

Exceptions in staging presence:
- `sdl3` is present **only** under `/home/theobeast/.local/share/broadsword-sdk/sdl3-3.4.22-linux-x86_64` (absent from `bs-native-wave0`; `native/manifest.toml` declares `sdl3` as `windows-x86_64` only).
- `clap` and `openusd-fixtures` (`platform = "any"`) are present **only** under `/home/theobeast/.cache/bs-native-wave0/` (with `.broadsword-native.json` and `.broadsword-linux-stage.json`, no `build-receipt.json`).

### 1.3 Summary Matrix of Staged Linux SDKs & License/File Disagreements

| SDK | Linux Version (Measured) | Manifest Declared License | `build-receipt.json` License | Disagreement / Audit Finding |
|---|---|---|---|---|
| `ffmpeg-lgpl` | `9.1` (+ `openh264 2.6.0`, `zlib 1.4`, `xz 5.8.5`) | `LGPL-3.0-or-later` | `LGPL-3.0-or-later AND BSD-2-Clause AND Zlib AND 0BSD` | **Disagreement:** Manifest Linux `sources` and `license_files` omit bundled/linked `zlib` (`Zlib`) and `xz`/`liblzma` (`0BSD`). `share/licenses/ffmpeg/COPYING.GPLv3` is shipped as LGPLv3's incorporated base text (`--disable-gpl` verified). |
| `occt` | `8.0.2` (+ `freetype 2.14.2`, `fontconfig 2.16.0`, `zlib 1.4`, `expat 2.11.0`) | `LGPL-2.1-only` | `LGPL-2.1-only WITH OCCT-exception-1.0 AND FTL AND LicenseRef-fontconfig AND Zlib AND MIT` | **Disagreement:** Manifest omits `WITH OCCT-exception-1.0` from its SPDX string (though `OCCT_LGPL_EXCEPTION.txt` is in `license_files`), tags `fontconfig` as `HPND` vs receipt `LicenseRef-fontconfig`, and omits bundled/linked `zlib` (`Zlib`) and `expat` (`MIT`) from Linux `sources` and `license_files`. |
| `proj-gdal` | PROJ `9.9.0`, GDAL `3.13.3`, GEOS `3.14.1` (+ `sqlite 3.50.4`, `tiff 4.7.1`, `curl 8.18.0`, `zstd 1.5.7`, `zlib 1.4`, `xz 5.8.5`, `expat 2.11.0`) | `LGPL-2.1-only` | `MIT AND LGPL-2.1-only AND curl AND libtiff AND LicenseRef-SQLite-Public-Domain AND Zlib AND 0BSD AND BSD-3-Clause` | **Disagreement:** Manifest Linux `sources` and `license_files` omit bundled/linked `zstd`, `zlib`, `xz`, and `expat` (all present in `lib/` and `share/licenses/`). No standalone SQLite public-domain notice file exists in the staged SDK. `tiff` is `HPND` in manifest vs `libtiff` in receipt. |
| `openusd-native` | `26.08` (+ `oneTBB 2022.3.0`) | `TOST-1.0 AND Apache-2.0 AND MIT AND BSD-2-Clause AND BSD-3-Clause AND JSON AND BSL-1.0` | `TOST-1.0 AND Apache-2.0` | **Disagreement (two-way):** (a) Manifest lists `JSON` (Windows conda-forge string), but `JSON_checker` is absent from Linux binaries/headers. (b) Receipt declares only `TOST-1.0 AND Apache-2.0`, under-declaring bundled MIT/BSD/BSL code documented in `share/licenses/openusd/LICENSE.txt`. (c) Manifest Linux `license_files` omits `share/licenses/oneTBB.txt` even though `libtbb.so.12` is bundled. |
| `opencolorio` | `2.6.0` (+ 7 static deps + dynamic `zlib 1.4`, `expat 2.11.0`) | `BSD-3-Clause` | `BSD-3-Clause AND MIT AND Zlib` | **Disagreement:** Manifest Linux `sources` and `license_files` omit bundled/dynamically-linked `zlib` (`Zlib`) and `expat` (`MIT`) even though `libOpenColorIO.so.2.6` directly needs both and their license files exist on disk. Manifest also labels the 7 statically-linked private deps `linkage = "dynamic-permissive"`. |
| `oidn` | `2.5.1` (+ `oneTBB 2022.3.0`) | `Apache-2.0` | `Apache-2.0` | **Broken manifest path & omissions:** Manifest Linux `license_files` requires `share/doc/OpenImageDenoise/third-party-programs-oneTBB.txt`, which **does not exist** on disk; the actual file is `doc/third-party-programs-oneTBB.txt` (plus `share/licenses/oneTBB.txt` and `doc/third-party-programs-DPCPP.txt`). `doc/third-party-programs.txt` also lists BSD-3-Clause/MIT training/component notices. |
| `sdl3` | `3.4.22` | `Zlib` (Windows-only entry) | `Zlib` (`linkage: "dynamic"`) | **Platform/path mismatch:** Manifest marks `sdl3` `platform = "windows-x86_64"` with `license_files = ["LICENSE.txt"]` and `required_paths = ["SDL3.dll"]`, with no Linux target. Linux SDK stages `share/licenses/SDL3/LICENSE.txt` and `lib/libSDL3.so.0.4.22`. License text (`Zlib`) agrees. |
| `clap` | `1.2.11` | `MIT` | *(no receipt; archive)* | **Agreement:** Header-only (`0` ELFs), `LICENSE` is standard MIT, `include/clap/version.h` confirms `1.2.11`. |
| `lldb-dap` | `23.1.7` (+ `Python 3.14.11`, `ncurses 6.6`, `zlib 1.4`, `xz 5.8.5`, `expat 2.11.0`) | `Apache-2.0-with-LLVM-exception` | `Apache-2.0 WITH LLVM-exception AND Zlib AND MIT AND 0BSD AND Python-2.0 AND LicenseRef-ncurses` | **Disagreement:** Manifest Linux target declares `kind = "archive"` with only `include/llvm/Support/LICENSE.TXT` (a **303-byte pointer stub** lacking the full Apache-2.0 / LLVM-exception text). Actual staged Linux SDK also bundles and links Python 3.14.11, ncurses 6.6, expat, zlib, and xz with 6 additional license files under `share/licenses/`. |
| *`openusd-fixtures` (10th manifest pkg)* | `Kitchen_set` | `TOST-1.0` | *(no receipt; archive)* | **Critical disagreement:** On-disk `LICENSE.txt` is the **Pixar USD Kitchen Asset EULA** (personal non-commercial USD testing only; no redistribution without Pixar permission), directly contradicting `TOST-1.0`. |

---

## 2. Per-SDK Linux Inventory & Repo-Only Windows Notes

### 2.1 `ffmpeg-lgpl`

- **Linux staged paths:** `/home/theobeast/.local/share/broadsword-sdk/ffmpeg-lgpl-9.1-linux-x86_64` (266 receipt files; mirrored via hardlinks in `/home/theobeast/.cache/bs-native-wave0/ffmpeg-lgpl-9.1`).
- **Measured Linux version:** `ffmpeg version 9.1` (`libavutil 61.19.100`, `libavcodec 63.24.100`, `libavformat 63.16.100`, `libavdevice 63.5.100`, `libavfilter 12.8.100`, `libswscale 10.5.100`, `libswresample 7.6.100`); bundled `openh264 2.6.0` (`libopenh264.so.8`), `zlib 1.4` (`libz.so.1`), `xz 5.8.5` (`liblzma.so.5`).
- **Declared license vs. files on disk:**
  - `native/manifest.toml`: `license = "LGPL-3.0-or-later"`, `linkage = "dynamic-lgpl"`; Linux `sources` = `[ffmpeg 9.1 (LGPL-3.0-or-later), openh264 2.6.0 (BSD-2-Clause)]`; Linux `license_files` = `["LICENSE.txt", "share/licenses/openh264/LICENSE"]`.
  - `build-receipt.json`: `LGPL-3.0-or-later AND BSD-2-Clause AND Zlib AND 0BSD` (`sources`: `ffmpeg-9.1.tar.xz`, `openh264-2.6.0.tar.gz`, `zlib-1.4.tar.xz`, `xz-5.8.5.tar.xz`).
  - **License files actually present (10 files):**
    - `LICENSE.txt` (7,651 B — LGPLv3)
    - `share/licenses/ffmpeg/COPYING.LGPLv3` (7,651 B — LGPLv3)
    - `share/licenses/ffmpeg/COPYING.GPLv3` (35,147 B — GPLv3; accompanies LGPLv3 because LGPLv3 incorporates GPLv3 by reference; `NOTICE` explicitly states this build excludes GPL code)
    - `share/licenses/ffmpeg/LICENSE.md` (4,352 B — upstream FFmpeg license overview)
    - `share/licenses/ffmpeg/NOTICE` (5,467 B — SDK notice documenting configure flags, source hashes, IJG credit for `jfdctfst.c`/`jfdctint_template.c`/`jrevdct.c`, and Cisco OpenH264 AVC/H.264 patent notice stating Cisco's binary license does **not** cover this source build)
    - `share/licenses/ffmpeg/THIRD_PARTY.txt` (87,034 B — per-file upstream source notices)
    - `share/licenses/openh264/LICENSE` (1,295 B — BSD-2-Clause)
    - `share/licenses/zlib.txt` (1,002 B — Zlib) and `share/doc/zlib/zlib/LICENSE` (1,002 B — duplicate Zlib)
    - `share/licenses/liblzma.txt` (607 B — 0BSD)
  - **Disagreements:** Manifest Linux `sources` and `license_files` omit `zlib` (`Zlib`) and `xz`/`liblzma` (`0BSD`), even though both are shipped in `lib/` and listed in `DT_NEEDED`.
- **Recorded configure / build flags (`ffmpeg -buildconf` and `build-receipt.json`):**
  ```text
  --prefix=/opt/broadsword-sdk/ffmpeg-lgpl-9.1-linux-x86_64
  --enable-shared --disable-static --disable-autodetect
  --enable-zlib --enable-lzma
  --disable-gpl --disable-nonfree --enable-version3
  --disable-filter=perlin,codecview
  --disable-libx264 --disable-libx265 --disable-libxvid
  --enable-libopenh264 --enable-pic --disable-doc --disable-debug
  ```
  Sub-builds in receipt: `zlib` (`-DZLIB_BUILD_STATIC=OFF -DZLIB_BUILD_SHARED=ON`), `xz` (`-DBUILD_SHARED_LIBS=ON -DXZ_NLS=OFF -DXZ_DOC=OFF -DXZ_TOOL_SCRIPTS=OFF`).
- **Runtime capability evidence (`ffmpeg -L`, `-codecs`, `-encoders`, `-hwaccels`):**
  - `ffmpeg -L` reports LGPL v3 or later.
  - Zero GPL encoders (`libx264`, `libx265`, `libxvid` absent). Zero hardware acceleration methods (`-hwaccels` empty due to `--disable-autodetect`).
  - Enabled encoders include `libopenh264`, `ffv1`, `aac`, `flac`, `opus` (native experimental/built-in), `vorbis` (native), `ac3`, `eac3`, `dca`, `prores`, `dnxhd`, `mpeg4`, `wmav1`.
  - Enabled software decoders include `h264`, `libopenh264`, `hevc`, `vvc`, `av1`, `vp8`, `vp9`, `ffv1`, `aac`, `ac3`, `eac3`, `dca`, `flac`, `mp3`, `opus`, `vorbis`, `vc1`, `mpeg4`, `prores`, `dnxhd`.
- **Dynamic libraries loaded (`readelf -d` `NEEDED` & `ldd`, 12 ELFs total):**
  - `RUNPATH`: `$ORIGIN:$ORIGIN/../lib` (FFmpeg libs/bins) and `$ORIGIN` (`libopenh264`, `libz`, `liblzma`).
  - `lib/libavcodec.so.63.24.100`: `libswresample.so.7`, `libavutil.so.61`, `liblzma.so.5`, `libopenh264.so.8`, `libz.so.1`, `libm.so.6`, `libc.so.6`
  - `lib/libavformat.so.63.16.100`: `libavcodec.so.63`, `libavutil.so.61`, `libz.so.1`, `libm.so.6`, `libc.so.6`
  - `lib/libavfilter.so.12.8.100`: `libswscale.so.10`, `libavformat.so.63`, `libavcodec.so.63`, `libswresample.so.7`, `libavutil.so.61`, `libm.so.6`, `libc.so.6`
  - `lib/libavdevice.so.63.5.100`: `libavfilter.so.12`, `libavformat.so.63`, `libavcodec.so.63`, `libavutil.so.61`, `libc.so.6`
  - `lib/libavutil.so.61.19.100`, `lib/libswscale.so.10.5.100`, `lib/libswresample.so.7.6.100`: internal `libavutil` + `libm.so.6`, `libc.so.6`
  - `lib/libopenh264.so.2.6.0` (`SONAME: libopenh264.so.8`): `libstdc++.so.6`, `libm.so.6`, `libgcc_s.so.1`, `libc.so.6`
  - `lib/libz.so.1.4`, `lib/liblzma.so.5.8.5`: `libc.so.6`
  - `bin/ffmpeg`, `bin/ffprobe`: link all 7 FFmpeg `.so`s + `libm.so.6`, `libc.so.6` (`ffmpeg` also directly needs `libz.so.1`).
  - **Host system libraries resolved by `ldd`:** `libc.so.6`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1` only. Zero unresolved entries.
- **Windows facts (from repo files only; not measured on this host):**
  - `native/manifest.toml`: pins prebuilt `ffmpeg-n9.1-15-gf808c539ae-win64-lgpl-shared-9.1.zip` (`LGPL-3.0-or-later`, `LICENSE.txt`, shared DLLs `avcodec-63.dll`, `avformat-63.dll`, `avutil-61.dll`, `swscale-10.dll`, `swresample-7.dll`).
  - `THIRD_PARTY_NOTICES.md`: records verified flags for `ffmpeg.exe` (`--enable-version3 --enable-shared --disable-static --enable-libopenh264 --disable-libx264 --disable-libx265 --disable-libxavs2 --disable-libxvid`, zero `--enable-gpl`).
  - `.github/workflows/ci.yml` and `.github/workflows/nightly-full-suite.yml`: still install `choco install ffmpeg --version=9.1.0` on Windows runners as a fallback (documented in `REPLACEMENT-PLAN.md` as GPL Gyan.dev).
  - `platform/mediaio/docs/DEPENDENCIES.md`: stale text still describes Gyan.dev full build with `libx264` via `PATH` / WinGet.

---

### 2.2 `occt`

- **Linux staged paths:** `/home/theobeast/.local/share/broadsword-sdk/occt-8.0.2-linux-x86_64` (7,770 receipt files; mirrored via hardlinks in `/home/theobeast/.cache/bs-native-wave0/occt-8.0.2`). Linux C-ABI bridge at `/home/theobeast/.cache/bs-native-wave0/bridges/occt/libocct_c_bridge.so`.
- **Measured Linux version:** `8.0.2` (`Standard_Version.hxx`: `OCC_VERSION_COMPLETE "8.0.2"`); bundled `freetype 2.14.2` (`libfreetype.so.6.20.5`), `fontconfig 2.16.0` (`libfontconfig.so.1.15.0`), `zlib 1.4` (`libz.so.1.4`), `expat 2.11.0` (`libexpat.so.1.14.0`).
- **Declared license vs. files on disk:**
  - `native/manifest.toml`: `license = "LGPL-2.1-only"`, `linkage = "dynamic-lgpl"`; Linux `sources` = `[occt 8.0.2 (LGPL-2.1-only), freetype 2.14.2 (FTL), fontconfig 2.16.0 (HPND)]`; Linux `license_files` = `["share/doc/opencascade/LICENSE_LGPL_21.txt", "share/doc/opencascade/OCCT_LGPL_EXCEPTION.txt", "share/licenses/FTL.TXT", "share/licenses/fontconfig.txt"]`.
  - `build-receipt.json`: `LGPL-2.1-only WITH OCCT-exception-1.0 AND FTL AND LicenseRef-fontconfig AND Zlib AND MIT`. Receipt `sources` additionally records `zlib-1.4.tar.xz`, `expat-2.11.0.tar.xz`, and build-time headers/tools `gperf-3.1.tar.gz`, `xorgproto-2024.1.tar.xz`, `libX11-1.8.13.tar.xz`, `libglvnd-1.7.0.tar.gz`.
  - **License files actually present (7 files):**
    - `share/doc/opencascade/LICENSE_LGPL_21.txt` (26,434 B — LGPL 2.1)
    - `share/doc/opencascade/OCCT_LGPL_EXCEPTION.txt` (663 B — Open CASCADE exception v1.0 to LGPL 2.1)
    - `share/licenses/FTL.TXT` (6,743 B — FreeType Project License)
    - `share/licenses/fontconfig.txt` (8,616 B — `fontconfig/COPYING`, HPND-variant notice)
    - `share/licenses/expat.txt` (1,144 B — MIT)
    - `share/licenses/zlib.txt` (1,002 B — Zlib) and `share/doc/zlib/zlib/LICENSE` (1,002 B — duplicate Zlib)
  - **Disagreements:** (1) Manifest SPDX string omits `WITH OCCT-exception-1.0` even though `OCCT_LGPL_EXCEPTION.txt` is required. (2) Manifest labels `fontconfig` as `HPND` while `build-receipt.json` uses `LicenseRef-fontconfig`. (3) Manifest Linux `sources` and `license_files` omit bundled/linked `zlib` (`Zlib`) and `expat` (`MIT`).
- **Recorded configure / build flags (`build-receipt.json` & `lib/cmake/opencascade/OpenCASCADEConfig.cmake`):**
  - OCCT CMake flags: `-DBUILD_LIBRARY_TYPE=Shared -DBUILD_USE_PCH=ON -DUSE_VTK=OFF -DUSE_FFMPEG=OFF -DUSE_TBB=OFF -DUSE_RAPIDJSON=OFF -DUSE_FREEIMAGE=OFF -DUSE_FREETYPE=ON -DBUILD_MODULE_Draw=OFF -DCMAKE_INSTALL_RPATH=$ORIGIN`.
  - Confirmed in `OpenCASCADEConfig.cmake`: `OpenCASCADE_WITH_TCL OFF`, `OpenCASCADE_WITH_FREETYPE ON`, `OpenCASCADE_WITH_FREEIMAGE OFF`, `OpenCASCADE_WITH_TBB OFF`, `OpenCASCADE_WITH_VTK OFF`, `OpenCASCADE_WITH_FFMPEG OFF`, `OpenCASCADE_WITH_GLES2 OFF`.
  - Confirmed in `OpenCASCADECompileDefinitionsAndFlags-release.cmake`: `HAVE_XLIB`, `HAVE_FREETYPE`, `HAVE_OPENGL_EXT`.
  - FreeType: `-DBUILD_SHARED_LIBS=ON -DFT_REQUIRE_ZLIB=ON -DFT_DISABLE_BZIP2=ON -DFT_DISABLE_PNG=ON -DFT_DISABLE_HARFBUZZ=ON -DFT_DISABLE_BROTLI=ON`.
  - fontconfig: `--disable-static --enable-shared --with-expat=... --disable-docs --disable-cache-build --with-default-fonts=/usr/share/fonts`.
- **Specific RW0 check — FreeImage vs. fontconfig & dynamic libraries loaded (63 ELFs total):**
  - **FreeImage:** **Not present and not linked anywhere** (`0` FreeImage files, `0` `NEEDED` references across all 63 ELFs).
  - **fontconfig & X11:** **Present and linked.** `libTKService.so.8.0.2` directly declares:
    `NEEDED: [libTKMath.so.8.0, libX11.so.6, libfontconfig.so.1, libfreetype.so.6, libTKernel.so.8.0, libstdc++.so.6, libm.so.6, libgcc_s.so.1, libc.so.6]`.
  - `libfontconfig.so.1.15.0` directly needs `libfreetype.so.6`, `libexpat.so.1`, `libc.so.6`; `libfreetype.so.6.20.5` directly needs `libz.so.1`, `libc.so.6`.
  - `libTKOpenGl.so.8.0.2` (not used by the bridge) directly needs `libTKService.so.8.0`, `libGL.so.1`, `libX11.so.6`.
  - **Critical RW1 finding for the 18-library CAD bridge (`libocct_c_bridge.so`):**
    - `libocct_c_bridge.so` directly `NEEDED`s 13 OCCT libraries (`libTKernel`, `libTKMath`, `libTKG3d`, `libTKGeomBase`, `libTKBRep`, `libTKTopAlgo`, `libTKPrim`, `libTKBO`, `libTKShHealing`, `libTKFillet`, `libTKMesh`, `libTKXSBase`, `libTKDESTEP`; `RUNPATH: [$ORIGIN]`, so it relies on caller/loader resolving the OCCT SDK `lib/`).
    - Because `libTKDESTEP.so.8.0` directly needs `libTKXCAF.so.8.0`, which directly needs `libTKService.so.8.0`, loading `libocct_c_bridge.so` transitively pulls **`libfontconfig.so.1`**, **`libfreetype.so.6`**, **`libexpat.so.1`**, **`libz.so.1`**, and host **`libX11.so.6`** (`libxcb.so.1`, `libXau.so.6`, `libXdmcp.so.6`), even though no GUI or rendering occurs.
  - 9 `fc-*` CLI tools (`fc-cache`, `fc-cat`, `fc-conflist`, `fc-list`, `fc-match`, `fc-pattern`, `fc-query`, `fc-scan`, `fc-validate`) are also installed in `bin/` (`RUNPATH: [$ORIGIN/../lib]`).
  - **Host system libraries resolved by `ldd` across the SDK:** `libc.so.6`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1`, `libX11.so.6`, `libxcb.so.1`, `libXau.so.6`, `libXdmcp.so.6`, and (via `libTKOpenGl.so.8.0.2` only) `libGL.so.1`, `libGLX.so.0`, `libGLdispatch.so.0`.
- **Windows facts (from repo files only; not measured on this host):**
  - `native/manifest.toml`: pins 19 conda-forge `win-64` components (`occt 8.0.2-novtk` LGPL-2.1-only, `freeimage 3.18.0` FIPL-1.0, `libraw 0.22.3` LGPL-2.1-only, `freetype`/`libfreetype6 2.15.0` FTL, plus `imath`, `lcms2`, `lerc`, `libdeflate`, `libjpeg-turbo`, `liblzma`, `libpng`, `libtiff`, `libwebp-base`, `libzlib`, `openexr`, `openjpeg`, `openjph`, `zstd`). Notice Windows does **not** list `fontconfig`, whereas it **does** require `Library/bin/FreeImage.dll`, `raw.dll`, `freetype.dll`, and `zlib.dll` alongside `TKService.dll` and `TKDESTEP.dll`.
  - `domains/cad/brep-kernel/native/build_bridge.py`: compiles `broadsword_occt.dll` with MSVC `cl.exe` dynamically linking the same 18 `OCCT_LIBS` (`TKernel` .. `TKDESTEP`).

---

### 2.3 `proj-gdal` (and Bundled GEOS)

- **Linux staged paths:** `/home/theobeast/.local/share/broadsword-sdk/proj-gdal-9.9.0-3.13.3-linux-x86_64` (1,771 receipt files; mirrored via hardlinks in `/home/theobeast/.cache/bs-native-wave0/proj-gdal-3.13.3`).
- **Measured Linux versions:** PROJ `9.9.0` (`bin/proj`), GDAL `3.13.3 "Iowa City"` (`bin/gdalinfo --version`, 132 raster / 66 vector format lines excluding header), GEOS `3.14.1` (`bin/geos-config --version`), SQLite `3.50.4`, libtiff `4.7.1`, curl `8.18.0`, zstd `1.5.7`, zlib `1.4`, xz `5.8.5`, expat `2.11.0`.
- **Declared license vs. files on disk:**
  - `native/manifest.toml`: package `license = "LGPL-2.1-only"`, `linkage = "dynamic-lgpl"`; Linux `sources` = 6 entries (`proj 9.9.0` MIT, `gdal 3.13.3` MIT, `sqlite 3.50.4` blessing, `tiff 4.7.1` HPND, `curl 8.18.0` curl, `geos 3.14.1` LGPL-2.1-only); Linux `license_files` = 5 files (`share/doc/proj/COPYING`, `share/gdal/LICENSE.TXT`, `share/licenses/curl-8.18.0.txt`, `share/licenses/geos-3.14.1.txt`, `share/licenses/tiff-4.7.1.txt`).
  - `build-receipt.json`: `MIT AND LGPL-2.1-only AND curl AND libtiff AND LicenseRef-SQLite-Public-Domain AND Zlib AND 0BSD AND BSD-3-Clause`; `sources` = 10 tarballs (adding `zstd-1.5.7`, `zlib-1.4`, `xz-5.8.5`, `expat-2.11.0`).
  - **License files actually present (10 files):**
    - `share/doc/proj/COPYING` (1,784 B — MIT)
    - `share/gdal/LICENSE.TXT` (21,841 B — GDAL/OGR MIT + bundled internal codec/library notices)
    - `share/licenses/curl-8.18.0.txt` (1,088 B — curl)
    - `share/licenses/geos-3.14.1.txt` (26,530 B — LGPL 2.1)
    - `share/licenses/tiff-4.7.1.txt` (2,416 B — LibTIFF license)
    - `share/licenses/expat.txt` (1,144 B — MIT)
    - `share/licenses/liblzma.txt` (607 B — 0BSD)
    - `share/licenses/zlib.txt` (1,002 B — Zlib) and `share/doc/zlib/zlib/LICENSE` (1,002 B — duplicate Zlib)
    - `share/licenses/zstd-1.5.7.txt` (1,549 B — BSD-3-Clause)
  - **Disagreements:** (1) Manifest Linux `sources` and `license_files` omit bundled/linked `zstd`, `zlib`, `xz`, and `expat` (all shipped in `lib/` and `share/licenses/`). (2) No standalone SQLite public-domain / `blessing` notice file is present in the staged SDK. (3) `tiff` is declared `HPND` in manifest vs `libtiff` in receipt. (4) `share/gdal/LICENSE.TXT` covers GDAL's compiled-in internal TIFF/GeoTIFF/PNG/JPEG implementations enabled by `-DGDAL_USE_*_INTERNAL=ON`.
- **Recorded configure / build flags (`build-receipt.json`):**
  - **GDAL 3.13.3:** `-DBUILD_SHARED_LIBS=ON -DGDAL_AUTOLOAD_PLUGINS=OFF -DGDAL_USE_EXTERNAL_LIBS=OFF -DGDAL_USE_SQLITE3=ON -DGDAL_USE_GEOS=ON -DGDAL_USE_CURL=ON -DGDAL_USE_ZLIB=ON -DGDAL_USE_EXPAT=ON -DGDAL_USE_TIFF_INTERNAL=ON -DGDAL_USE_GEOTIFF_INTERNAL=ON -DGDAL_USE_PNG_INTERNAL=ON -DGDAL_USE_JPEG_INTERNAL=ON -DGDAL_USE_POPPLER=OFF -DGDAL_USE_MYSQL=OFF -DGDAL_USE_GSL=OFF -DGDAL_USE_SFCGAL=OFF -DBUILD_PYTHON_BINDINGS=OFF -DBUILD_JAVA_BINDINGS=OFF -DBUILD_CSHARP_BINDINGS=OFF -DBUILD_TESTING=OFF -DCMAKE_INSTALL_RPATH=$ORIGIN:$ORIGIN/../lib`.
  - **PROJ 9.9.0:** `-DBUILD_SHARED_LIBS=ON -DENABLE_CURL=ON -DENABLE_TIFF=ON -DEMBED_PROJ_DATA_PATH=OFF -DBUILD_TESTING=OFF`.
  - **GEOS 3.14.1:** `-DBUILD_SHARED_LIBS=ON -DBUILD_TESTING=OFF`.
  - **SQLite 3.50.4:** `--disable-static --enable-shared --disable-readline --enable-rtree --soname=legacy`.
  - **TIFF 4.7.1:** `-Dtiff-static=OFF -Dtiff-tools=OFF -Djbig=OFF -Dwebp=OFF -Dzstd=OFF -Dlerc=OFF -Djpeg=OFF -Dlibdeflate=OFF -Dzlib=ON -Dlzma=ON`.
  - **curl 8.18.0:** `-DCURL_USE_OPENSSL=ON -DCURL_USE_LIBPSL=OFF -DBUILD_CURL_EXE=OFF -DBUILD_STATIC_LIBS=OFF -DCURL_USE_LIBSSH2=OFF -DCURL_USE_LIBSSH=OFF -DUSE_NGHTTP2=OFF -DUSE_LIBIDN2=OFF -DCURL_BROTLI=OFF -DCURL_ZSTD=ON -DCURL_ZLIB=ON -DCURL_DISABLE_LDAP=ON -DCURL_DISABLE_LDAPS=ON`.
  - **zstd 1.5.7 / zlib 1.4 / xz 5.8.5 / expat 2.11.0:** shared only, tools/tests/docs off.
- **Specific RW0 check — GDAL / GEOS & dynamic libraries loaded (50 ELFs total: 12 shared libs + 38 CLI bins):**
  - `lib/libgdal.so.39.3.13.3` (`SONAME: libgdal.so.39`, `RUNPATH: [$ORIGIN:$ORIGIN/../lib]`):
    - Direct `NEEDED`: `libz.so.1`, `libsqlite3.so.0`, `libexpat.so.1`, **`libgeos_c.so.1`**, `libproj.so.25`, `libcurl.so.4`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1`, `libc.so.6`, `ld-linux-x86-64.so.2`.
    - Transitive via `ldd`: **`libgeos.so.3.14.1`** (from `libgeos_c.so.1`), `libtiff.so.6` (from `libproj.so.25`), `liblzma.so.5` (from `libtiff.so.6`), `libzstd.so.1` (from `libcurl.so.4`), and host OpenSSL **`libssl.so.3`**, **`libcrypto.so.3`** (from `libcurl.so.4`).
    - Also confirmed in `lib/pkgconfig/gdal.pc` (`Libs.private: ... -lgeos_c ...`) and `lib/cmake/gdal/GDAL-targets-release.cmake` (`IMPORTED_LINK_DEPENDENT_LIBRARIES_RELEASE "CURL::libcurl_shared;PROJ::proj;GEOS::geos_c;expat::expat"`).
  - `lib/libgeos_c.so.1.20.5`: `NEEDED: [libgeos.so.3.14.1, libstdc++.so.6, libm.so.6, libgcc_s.so.1, libc.so.6]`.
  - `lib/libgeos.so.3.14.1`: `NEEDED: [libstdc++.so.6, libm.so.6, libgcc_s.so.1, libc.so.6, ld-linux-x86-64.so.2]`.
  - `lib/libproj.so.25.9.9.0`: `NEEDED: [libsqlite3.so.0, libcurl.so.4, libtiff.so.6, libstdc++.so.6, libm.so.6, libgcc_s.so.1, libc.so.6]`.
  - `lib/libcurl.so.4.8.0`: `NEEDED: [libssl.so.3, libcrypto.so.3, libz.so.1, libzstd.so.1, libc.so.6]`.
  - `lib/libtiff.so.6.2.0`: `NEEDED: [libz.so.1, liblzma.so.5, libm.so.6, libc.so.6]`.
  - `bin/geosop` links `libgeos.so.3.14.1`; GDAL CLI tools (`gdal`, `gdalinfo`, `ogrinfo`, `ogr2ogr`, etc.) link `libgdal.so.39`; PROJ CLI tools (`proj`, `cs2cs`, `cct`, `geod`, `gie`, `projinfo`, `projsync`) link `libproj.so.25`.
  - **Host system libraries resolved by `ldd`:** `libc.so.6`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1`, **`libssl.so.3`**, **`libcrypto.so.3`** (host OpenSSL 3). Zero unresolved entries.
- **Windows facts (from repo files only; not measured on this host):**
  - `native/manifest.toml`: pins 37 conda-forge `win-64` components including `libgdal-core 3.13.3` (MIT), `proj 9.9.0` (MIT), **`geos 3.15.1` (LGPL-2.1-only)**, **`libiconv 1.18` (LGPL-2.1-only)**, **`freexl 2.0.0` (MPL-1.1)**, **`libspatialite 5.1.0` (MPL-1.1)**, `openssl 3.6.5` (Apache-2.0), `libcurl 8.23.0`, `libsqlite 3.55.0`, `libtiff 4.7.2`, `xerces-c 3.3.0`, `icu 79.1`, `libarchive 3.8.11`, `libjxl 0.13.0`, `libxml2-16 2.15.4`, `muparser 2.3.5`, `pcre2 10.49`, etc.
  - `required_paths` includes `Library/bin/geos_c.dll`, `iconv.dll`, `spatialite.dll`, `archive.dll`, `sqlite3.dll`, `libcurl.dll`, `libcrypto-3-x64.dll`, `libssl-3-x64.dll`.

---

### 2.4 `openusd-native`

- **Linux staged paths:** `/home/theobeast/.local/share/broadsword-sdk/openusd-native-26.08-linux-x86_64` (1,278 receipt files; mirrored via hardlinks in `/home/theobeast/.cache/bs-native-wave0/openusd-26.08`). Linux C-ABI bridge at `/home/theobeast/.cache/bs-native-wave0/bridges/openusd-native/libpxr_usd_c_bridge.so`.
- **Measured Linux version:** `26.08` (`include/pxr/pxr.h`: `PXR_MAJOR_VERSION 0`, `PXR_MINOR_VERSION 26`, `PXR_PATCH_VERSION 8`, `PXR_VERSION 2608`); bundled `oneTBB 2022.3.0` (`libtbb.so.12`, `libtbbmalloc.so.2`).
- **Declared license vs. files on disk:**
  - `native/manifest.toml`: `license = "TOST-1.0 AND Apache-2.0 AND MIT AND BSD-2-Clause AND BSD-3-Clause AND JSON AND BSL-1.0"`, `linkage = "dynamic-permissive"`, `optional = true`; Linux `license_files` = `["share/licenses/openusd/LICENSE.txt", "share/licenses/openusd/NOTICE.txt"]`.
  - `build-receipt.json`: `TOST-1.0 AND Apache-2.0` (`sources`: `OpenUSD-26.08.tar.gz`, `oneTBB-2022.3.0.tar.gz`).
  - **License files actually present (3 files):**
    - `share/licenses/openusd/LICENSE.txt` (49,827 B — TOST-1.0 followed by 25+ bundled third-party license sections: RapidJSON, double-conversion, OpenEXR/IlmBase/Half, libdeflate, Apple QA1361, LZ4, stb, pugixml, Vulkan examples, pbrt, Draco, Roboto/Roboto Mono fonts, VMA, Cycles IES reader, Spirv Reflect, khrplatform.h, surfgrad, Tessil robin-map, CLI11, PEGTL, Doxygen Awesome, LibAvif/libyuv/libaom, boost)
    - `share/licenses/openusd/NOTICE.txt` (172 B — `Universal Scene Description / Copyright 2016 Pixar`)
    - `share/licenses/oneTBB.txt` (11,357 B — Apache-2.0)
  - **Disagreements:** (1) Manifest Linux `license_files` omits `share/licenses/oneTBB.txt` even though `libtbb.so.12` and `libtbbmalloc.so.2` are bundled in `lib/`. (2) `build-receipt.json` declares only `TOST-1.0 AND Apache-2.0`, omitting the MIT/BSD/BSL third-party components compiled into OpenUSD (e.g., RapidJSON, double-conversion, LZ4, libdeflate, PEGTL, boost subset). (3) Conversely, manifest includes `JSON` (from Windows conda-forge metadata), which refers only to RapidJSON's `bin/jsonchecker/` — not present in the staged Linux build (see below).
- **Specific RW0 check — Bundled JSON parser (`RapidJSON` vs. `JSON_checker`):**
  - **Bundled parser:** **RapidJSON** (MIT), compiled privately inside `lib/libusd_js.so` under `pxr::rapidjson::*` (`GenericReader`, `GenericDocument`, `Writer`, `PrettyWriter`, `StrtodDiyFp`, `GetParseError_En`, etc., verified by `nm -DC` and `strings`).
  - **Headers installed:** `include/pxr/base/js/` installs only Pixar's wrapper headers (`api.h`, `converter.h`, `json.h`, `types.h`, `utils.h`, `value.h`) — no `rapidjson/` headers are exposed. Note `include/pxr/base/pegtl/pegtl/contrib/json.hpp` and `json_pointer.hpp` are also installed as part of OpenUSD's bundled PEGTL headers.
  - **`JSON_checker` / `bin/jsonchecker/` absence:** Recursive file search and `strings`/`grep` across the entire staged Linux SDK found **zero** `jsonchecker` files, **zero** `JSON_checker` symbols or strings in any of the 56 ELF binaries, and **zero** occurrences of `"Good, not Evil"` in code or headers. The **only** hits are inside `share/licenses/openusd/LICENSE.txt` (lines 183–233), which quotes Tencent's upstream RapidJSON license text verbatim — including Tencent's statement: *"To avoid the problematic JSON license in your own projects, it's sufficient to exclude the bin/jsonchecker/ directory, as it's the only code under the JSON license."*
- **Recorded configure / build flags (`build-receipt.json` & `pxrConfig.cmake`):**
  ```text
  -DBUILD_SHARED_LIBS=ON
  -DPXR_ENABLE_PYTHON_SUPPORT=OFF -DPXR_BUILD_IMAGING=OFF
  -DPXR_BUILD_USD_IMAGING=OFF -DPXR_BUILD_USDVIEW=OFF
  -DPXR_BUILD_TESTS=OFF -DPXR_BUILD_EXAMPLES=OFF
  -DPXR_BUILD_TUTORIALS=OFF -DPXR_BUILD_DOCUMENTATION=OFF
  -DPXR_BUILD_USD_TOOLS=ON -DPXR_ENABLE_MATERIALX_SUPPORT=OFF
  -DPXR_ENABLE_OPENVDB_SUPPORT=OFF -DPXR_ENABLE_PTEX_SUPPORT=OFF
  -DPXR_ENABLE_PRECOMPILED_HEADERS=OFF
  ```
  `include/pxr/pxr.h` confirms `PXR_PYTHON_SUPPORT_ENABLED` is disabled (`#if 0`) and `PXR_PREFER_SAFETY_OVER_SPEED` is enabled (`#if 1`).
- **Dynamic libraries loaded (`readelf -d` `NEEDED` & `ldd`, 56 ELFs total: 48 USD `.so`s + 2 TBB `.so`s + 6 CLI tools):**
  - `RUNPATH`: `$ORIGIN` (all `lib/*.so`) and `$ORIGIN/../lib` (all `bin/*`: `sdfdump`, `sdffilter`, `usdcat`, `usdchecker`, `usdtree`, `usdzip`).
  - `libusd_usd.so` needs 13 internal `libusd_*.so` libraries (`kind`, `pcp`, `sdf`, `ar`, `plug`, `ts`, `vt`, `work`, `gf`, `trace`, `js`, `tf`, `arch`) + `libtbb.so.12` + system C/C++ runtime.
  - `libusd_js.so` needs `libusd_tf.so`, `libstdc++.so.6`, `libgcc_s.so.1`, `libc.so.6`.
  - **Linux C-ABI bridge (`libpxr_usd_c_bridge.so`):** directly `NEEDED`s `libusd_usd.so`, `libusd_usdGeom.so`, `libusd_usdLux.so`, `libusd_usdShade.so`, `libusd_usdSkel.so`, `libusd_sdf.so`, `libusd_tf.so`, `libusd_vt.so`, `libusd_gf.so`, `libusd_plug.so`, `libtbb.so.12` (`RUNPATH: [$ORIGIN]`; relies on caller/loader resolving SDK `lib/`).
  - **Host system libraries resolved by `ldd`:** `libc.so.6`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1` only. Zero Python, MaterialX, OpenSubdiv, hwloc, or zlib dependencies on Linux.
- **Windows facts (from repo files only; not measured on this host):**
  - `native/manifest.toml` and `core/scene/native/build_bridge.py`: pin 8 conda-forge `win-64` components (`openusd 26.08-py313`, `tbb`/`tbb-devel 2023.2.0` Apache-2.0, `libmaterialx 1.39.5` Apache-2.0 AND MIT, `libopensubdiv 3.7.0` TOST-1.0, `libhwloc 2.15.0` BSD-3-Clause, `python 3.13.18` Python-2.0, `libzlib 1.3.2` Zlib).
  - Windows `required_paths` includes `usd_python.dll`, `usd_hd.dll`, `usd_hdMtlx.dll`, `MaterialXCore.dll`, `MaterialXFormat.dll`, `osdCPU.dll`, `hwloc-15.dll`, `zlib.dll`, `python313.dll`, and `build_bridge.py` links `usd_python.lib` and `python313.lib` into `bsw_usd_bridge.dll` via MSVC `cl.exe`.

---

### 2.5 `opencolorio`

- **Linux staged paths:** `/home/theobeast/.local/share/broadsword-sdk/opencolorio-2.6.0-linux-x86_64` (68 receipt files; mirrored via hardlinks in `/home/theobeast/.cache/bs-native-wave0/opencolorio-2.6.0`, symlinked from `broadsword-sdk/opencolorio-2.6.0`). Linux C-ABI bridge at `/home/theobeast/.cache/bs-native-wave0/bridges/opencolorio/libocio_c_bridge.so` (and `/home/theobeast/.local/share/broadsword-sdk/bridges/opencolorio/libocio_c_bridge.so`).
- **Measured Linux version:** `2.6.0` (`OpenColorABI.h`: `OCIO_VERSION_FULL_STR "2.6.0"`, `OpenColorIO.pc`: `Version: 2.6.0`).
- **Declared license vs. files on disk:**
  - `native/manifest.toml`: `license = "BSD-3-Clause"`, `linkage = "dynamic-permissive"`; Linux `sources` = 8 entries (`opencolorio 2.6.0` BSD-3-Clause, `yaml-cpp 0.9.0` MIT, `pystring 1.1.4` BSD-3-Clause, `imath 3.2.3` BSD-3-Clause, `minizip-ng 4.2.2` Zlib, `lcms2 2.17` MIT, `libdeflate 1.25` MIT, `openexr 3.3.5` BSD-3-Clause — all tagged `linkage = "dynamic-permissive"` even though a comment notes the 7 private deps are statically linked); Linux `license_files` = 8 files corresponding to those 8 entries.
  - `build-receipt.json`: `BSD-3-Clause AND MIT AND Zlib`; `sources` = 10 tarballs (adds `zlib-1.4.tar.xz` and `expat-2.11.0.tar.xz`).
  - **License files actually present (11 files):** All 8 manifest files (`opencolorio`, `yaml-cpp`, `pystring`, `Imath`, `minizip-ng`, `Little-CMS`, `libdeflate`, `openexr`) **plus** `share/licenses/expat.txt` (1,144 B — MIT), `share/licenses/zlib.txt` (1,002 B — Zlib), and `share/doc/zlib/zlib/LICENSE` (1,002 B — duplicate Zlib).
  - **Disagreements:** (1) Manifest Linux `sources` and `license_files` omit `zlib` (`Zlib`) and `expat` (`MIT`), even though both are bundled as `.so` files and directly required by `libOpenColorIO.so.2.6`. (2) Manifest labels the 7 statically-linked private dependencies `linkage = "dynamic-permissive"` (they are built with `-DBUILD_SHARED_LIBS=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON`; `strings` confirms `YAML`, `pystring`, `Imath`, `mz_zip` in `libOpenColorIO.so.2.6.0` and `OpenEXR`/`Imf_3` in `ocioconvert`/`ociolutimage`).
- **Recorded configure / build flags (`build-receipt.json`):**
  - OCIO: `-DBUILD_SHARED_LIBS=ON -DOCIO_BUILD_APPS=ON -DOCIO_USE_OIIO_FOR_APPS=OFF -DCMAKE_DISABLE_FIND_PACKAGE_OpenGL=ON -DCMAKE_DISABLE_FIND_PACKAGE_GLEW=ON -DCMAKE_DISABLE_FIND_PACKAGE_GLUT=ON -DOCIO_BUILD_PYTHON=OFF -DOCIO_BUILD_JAVA=OFF -DOCIO_BUILD_OPENFX=OFF -DOCIO_BUILD_NUKE=OFF -DOCIO_BUILD_DOCS=OFF -DOCIO_BUILD_TESTS=OFF -DOCIO_BUILD_GPU_TESTS=OFF -DOCIO_INSTALL_EXT_PACKAGES=NONE -DCMAKE_INSTALL_RPATH=$ORIGIN:$ORIGIN/../lib`.
  - Static deps (`-DBUILD_SHARED_LIBS=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON`): `yaml-cpp`, `pystring`, `Imath`, `minizip-ng` (`-DMZ_ZLIB=ON -DMZ_BZIP2=OFF -DMZ_LZMA=OFF -DMZ_ZSTD=OFF -DMZ_OPENSSL=OFF -DMZ_ICONV=OFF`), `Little-CMS`, `libdeflate`, `openexr`.
  - Dynamic bundled deps: `zlib 1.4` (`-DZLIB_BUILD_SHARED=ON`), `expat 2.11.0` (`-DEXPAT_SHARED_LIBS=ON`).
- **Dynamic libraries loaded (`readelf -d` `NEEDED` & `ldd`, 14 ELFs total: 3 `.so`s + 11 `ocio*` CLI tools):**
  - `lib/libOpenColorIO.so.2.6.0` (`SONAME: libOpenColorIO.so.2.6`, `RUNPATH: [$ORIGIN:$ORIGIN/../lib]`): `libexpat.so.1`, `libz.so.1`, `libstdc++.so.6`, `libm.so.6`, `libgcc_s.so.1`, `libc.so.6`, `ld-linux-x86-64.so.2`.
  - `lib/libexpat.so.1.14.0`, `lib/libz.so.1.4`: `libc.so.6` (`RUNPATH: [$ORIGIN]`).
  - CLI apps (`ocioarchive`, `ociobakelut`, `ociocheck`, `ociochecklut`, `ocioconvert`, `ociolutimage`, `ociomakeclf`, `ociomergeconfigs`, `ocioperf`, `ociowrite`): link `libOpenColorIO.so.2.6` (plus `libz.so.1` for `ocioarchive`); `ociocpuinfo` links only `libstdc++.so.6`, `libc.so.6`.
  - **Linux C-ABI bridge (`libocio_c_bridge.so`):** `NEEDED: [libOpenColorIO.so.2.6, libstdc++.so.6, libc.so.6, ld-linux-x86-64.so.2]`, `RUNPATH: [$ORIGIN]`.
  - **Host system libraries resolved by `ldd`:** `libc.so.6`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1` only. Zero OpenGL, OpenSSL, bzip2, xz, or zstd dynamic links on Linux.
- **Windows facts (from repo files only; not measured on this host):**
  - `native/manifest.toml`: pins 12 MSYS2 `clang64` components (`opencolorio 2.6.0-3` BSD-3-Clause, `expat 2.11.0-1` MIT, `imath 3.2.3-3` BSD-3-Clause, `yaml-cpp 0.9.0-1` MIT, `minizip-ng 4.2.2-2` Zlib, `zlib 1.4-2` Zlib, `bzip2 1.0.8-4` bzip2-1.0.6, `xz 5.8.5-1` 0BSD, `zstd 1.6.0-1` BSD-3-Clause, `openssl 4.1.1-2` Apache-2.0, `libcxx-runtime 23.1.7-1` and `libunwind 23.1.7-1` Apache-2.0-with-LLVM-exception).
  - `platform/color/native/build_bridge.py`: builds `clang64/bin/ocio_c_bridge.dll` with `lldb-dap/bin/clang++.exe` against `libOpenColorIO.dll.a` (MSYS2 clang64 ABI).

---

### 2.6 `oidn`

- **Linux staged paths:** `/home/theobeast/.local/share/broadsword-sdk/oidn-2.5.1-linux-x86_64` (22 receipt files; mirrored via hardlinks in `/home/theobeast/.cache/bs-native-wave0/oidn-2.5.1`).
- **Measured Linux version:** `2.5.1` (`include/OpenImageDenoise/config.h`: `OIDN_VERSION_STRING "2.5.1"`, `OIDN_DEVICE_CPU` defined, `SYCL/CUDA/HIP/METAL` undefined, `OIDN_FILTER_RT` and `OIDN_FILTER_RTLIGHTMAP` defined).
- **Declared license vs. files on disk:**
  - `native/manifest.toml`: `license = "Apache-2.0"`, `linkage = "dynamic-permissive"`, `optional = true`; Linux `license_files` = `["doc/LICENSE.txt", "doc/third-party-programs.txt", "share/doc/OpenImageDenoise/third-party-programs-oneTBB.txt"]`.
  - `build-receipt.json`: `Apache-2.0`. Receipt `sources` lists `oidn-2.5.1.src.tar.gz`, `oneTBB-2022.3.0.tar.gz`, and build-only toolchain sources (`m4 1.4.20`, `bison 3.8.2`, `flex 2.6.4`, `zstd 1.5.7`, `zlib 1.4`, `libxml2 2.13.9`, `LLVM 21.1.8`, `ispc 1.30.0`) used to compile ISPC/OIDN.
  - **License / notice files actually present (5 files):**
    - `doc/LICENSE.txt` (11,358 B — Apache-2.0)
    - `doc/third-party-programs.txt` (34,574 B — notices for oneTBB Apache-2.0, PyTorch BSD-3-Clause, pytorch-msssim MIT, etc.)
    - `doc/third-party-programs-oneTBB.txt` (11,631 B — oneTBB third-party notices)
    - `doc/third-party-programs-DPCPP.txt` (6,006 B — Intel DPC++ notices from upstream tarball; SYCL/DPC++ device is OFF in this build)
    - `share/licenses/oneTBB.txt` (11,357 B — Apache-2.0)
  - **Disagreements:** (1) **Missing declared path:** `share/doc/OpenImageDenoise/third-party-programs-oneTBB.txt` declared in `native/manifest.toml` does **not** exist on disk; the file is located at `doc/third-party-programs-oneTBB.txt`. (2) `share/licenses/oneTBB.txt` is present on disk but not listed in manifest `license_files`.
- **Recorded configure / build flags (`build-receipt.json` & `OpenImageDenoiseConfig.cmake`):**
  ```text
  -DOIDN_DEVICE_CPU=ON -DOIDN_DEVICE_SYCL=OFF -DOIDN_DEVICE_CUDA=OFF
  -DOIDN_DEVICE_HIP=OFF -DOIDN_DEVICE_METAL=OFF
  -DOIDN_APPS=OFF -DOIDN_ZIP_MODE=ON
  ```
  Weights are embedded in `lib/libOpenImageDenoise_core.so.2.5.1` (49 MiB).
- **Dynamic libraries loaded (`readelf -d` `NEEDED` & `ldd`, 5 ELFs total):**
  - `lib/libOpenImageDenoise.so.2.5.1` (`SONAME: libOpenImageDenoise.so.2`, `RUNPATH: [$ORIGIN/../lib]`): `libOpenImageDenoise_core.so.2.5.1`, `libstdc++.so.6`, `libgcc_s.so.1`, `libc.so.6`.
  - `lib/libOpenImageDenoise_core.so.2.5.1` (`RUNPATH: [$ORIGIN/../lib]`): `libstdc++.so.6`, `libgcc_s.so.1`, `libc.so.6`, `ld-linux-x86-64.so.2`.
  - `lib/libOpenImageDenoise_device_cpu.so.2.5.1` (`RUNPATH: [$ORIGIN/../lib]`): `libOpenImageDenoise_core.so.2.5.1`, `libtbb.so.12`, `libstdc++.so.6`, `libm.so.6`, `libgcc_s.so.1`, `libc.so.6`.
  - `lib/libtbb.so.12` (`RUNPATH: [$ORIGIN]`): `libstdc++.so.6`, `libgcc_s.so.1`, `libc.so.6`, `ld-linux-x86-64.so.2`.
  - `lib/libtbbmalloc.so.2` (`RUNPATH: [$ORIGIN]`): `libc.so.6`.
  - **Host system libraries resolved by `ldd`:** `libc.so.6`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1` only. Zero GPU runtime links (`CUDA`/`HIP`/`SYCL` all off).
- **Windows facts (from repo files only; not measured on this host):**
  - `native/manifest.toml`: pins official prebuilt `oidn-2.5.1.x64.windows.zip` (`Apache-2.0`, `doc/LICENSE.txt`, `doc/third-party-programs.txt`, `bin/OpenImageDenoise.dll`, `bin/OpenImageDenoise_core.dll`).
  - `platform/mediaio/docs/DEPENDENCIES.md`: notes embedded weights in `OpenImageDenoise_core.dll` (50.6 MB) and support for `OpenImageDenoise_device_cpu.dll` + `tbb12.dll` and `OpenImageDenoise_device_cuda.dll`.

---

### 2.7 `sdl3`

- **Linux staged paths:** `/home/theobeast/.local/share/broadsword-sdk/sdl3-3.4.22-linux-x86_64` (85 receipt files). **Not** mirrored under `/home/theobeast/.cache/bs-native-wave0/`.
- **Measured Linux version:** `3.4.22` (`lib/libSDL3.so.0.4.22`, `build-receipt.json`).
- **Declared license vs. files on disk:**
  - `native/manifest.toml`: `platform = "windows-x86_64"`, `license = "Zlib"`, `linkage = "dynamic-permissive"`, `optional = true`, `license_files = ["LICENSE.txt"]`, `required_paths = ["SDL3.dll"]`. Comment notes: *"Sound on Windows. The Linux SDK builds its own copy of SDL3."*
  - `build-receipt.json`: `license = "Zlib"`, `linkage = "dynamic"`. Receipt `sources` lists `SDL3-3.4.22.tar.gz` plus 17 compile-time header/protocol tarballs (`expat 2.11.0`, `pipewire 1.4.9`, `pulseaudio 17.0`, `alsa-lib 1.2.14`, `wayland 1.23.1`, `libxcb 1.17.0`, `xcb-proto 1.17.0`, `libxkbcommon 1.8.1`, `xorgproto 2024.1`, `libX11 1.8.13`, `libglvnd 1.7.0`, `libXcursor 1.2.3`, `libXext 1.3.6`, `libXfixes 6.0.1`, `libXi 1.8.2`, `libXrandr 1.5.4`, `libXrender 0.9.12`). None of those 17 libraries are shipped in `sdl3-3.4.22-linux-x86_64/lib/` or `DT_NEEDED`; SDL3 loads host backends via `dlopen`.
  - **License file actually present (1 file):** `share/licenses/SDL3/LICENSE.txt` (884 B — Zlib, Copyright 1997–2026 Sam Lantinga).
  - **Disagreements:** License text (`Zlib`) agrees, but `native/manifest.toml` has **no** `[packages.targets.linux-x86_64]` target (so Linux `share/licenses/SDL3/LICENSE.txt` and `lib/libSDL3.so.0` are unverified by `native_deps.py`), and `THIRD_PARTY_NOTICES.md` §2 top-level bundle table omits `sdl3` entirely (9 rows despite heading "10 Packages").
- **Recorded configure / build flags (`build-receipt.json`):**
  ```text
  -DCMAKE_INSTALL_RPATH=$ORIGIN -DSDL_RELOCATABLE=ON -DSDL_RPATH=OFF
  -DSDL_SHARED=ON -DSDL_STATIC=OFF -DSDL_TEST_LIBRARY=OFF
  -DSDL_X11=ON -DSDL_X11_SHARED=ON -DSDL_X11_XTEST=OFF -DSDL_X11_XSCRNSAVER=OFF
  -DSDL_WAYLAND=ON -DSDL_WAYLAND_SHARED=ON -DSDL_WAYLAND_LIBDECOR=OFF -DSDL_KMSDRM=OFF
  -DSDL_ALSA=ON -DSDL_ALSA_SHARED=ON -DSDL_PIPEWIRE=ON -DSDL_PIPEWIRE_SHARED=ON
  -DSDL_PULSEAUDIO=ON -DSDL_PULSEAUDIO_SHARED=ON
  -DSDL_JACK=OFF -DSDL_SNDIO=OFF -DSDL_LIBUDEV=OFF -DSDL_DBUS=OFF -DSDL_IBUS=OFF
  ```
  Note: `.github/workflows/ci.yml` (`check-linux` job) builds a separate console-only SDL3 3.4.22 (`-DSDL_UNIX_CONSOLE_BUILD=ON -DSDL_X11=OFF -DSDL_WAYLAND=OFF -DSDL_JACK=OFF -DSDL_SNDIO=OFF`) for headless `audio-device` tests.
- **Dynamic libraries loaded (`readelf -d` `NEEDED`, `ldd`, and `dlopen` strings, 1 ELF total):**
  - `lib/libSDL3.so.0.4.22` (`SONAME: libSDL3.so.0`, `RUNPATH: [$ORIGIN]`):
    - Direct `NEEDED` / `ldd`: **`libm.so.6`**, **`libc.so.6`** only.
    - Embedded `dlopen` target strings observed in `libSDL3.so.0.4.22` (loaded dynamically from host OS at runtime when enabled/probed):
      - Audio: `libpipewire-0.3.so.0`, `libpulse.so.0`, `libasound.so.2`
      - Wayland: `libwayland-client.so.0`, `libwayland-cursor.so.0`, `libwayland-egl.so.1`, `libxkbcommon.so.0`
      - X11: `libX11.so.6`, `libX11-xcb.so.1`, `libXcursor.so.1`, `libXext.so.6`, `libXfixes.so.3`, `libXi.so.6`, `libXrandr.so.2`
      - Graphics: `libvulkan.so.1`, `libGL.so.1`, `libOpenGL.so.0`, `libEGL.so.1`, `libGLESv2.so.2`, `libGLESv1_CM.so.1`, `libGLES_CM.so.1`
      - Optional tray/desktop probes: `libgtk-3.so.0`, `libgdk-3.so.0`, `libappindicator3.so.1`, `libayatana-appindicator3.so.1`, `libsteam_api.so`
- **Windows facts (from repo files only; not measured on this host):**
  - `native/manifest.toml`: pins official `SDL3-3.4.22-win32-x64.zip` (`Zlib`, `LICENSE.txt`, `SDL3.dll`), fetched by `.github/workflows/ci.yml` and `.github/workflows/nightly-full-suite.yml`.

---

### 2.8 `clap`

- **Linux staged paths:** `/home/theobeast/.cache/bs-native-wave0/clap-1.2.11` (103 files in `.broadsword-linux-stage.json`, sourced from `/home/theobeast/Desktop/Broadsword/shared/native/clap-1.2.11`; no directory in `~/.local/share/broadsword-sdk/`).
- **Measured version:** `1.2.11` (`include/clap/version.h`: `CLAP_VERSION_MAJOR 1`, `CLAP_VERSION_MINOR 2`, `CLAP_VERSION_REVISION 11`).
- **Declared license vs. files on disk:**
  - `native/manifest.toml`: `platform = "any"`, `license = "MIT"`, `linkage = "header-only"`, `license_files = ["LICENSE"]`.
  - **License file actually present (1 file):** `LICENSE` (1,072 B — MIT License, Copyright (c) 2021 Alexandre BIQUE).
  - **Disagreements:** **None.**
- **Configure / build flags:** None (header-only C ABI specification extracted from GitHub release zip).
- **Dynamic libraries loaded:** **None (`0` ELF binaries).**
- **Windows facts (from repo files only):** Identical `platform = "any"` archive (`clap-1.2.11.zip`, SHA-256 `3dd17eb9f85b6746a848ffb1876ca69d1895a7cdf7a701ab3bf9a516acd8aa65`).

---

### 2.9 `lldb-dap`

- **Linux staged paths:** `/home/theobeast/.local/share/broadsword-sdk/lldb-dap-23.1.7-linux-x86_64` (10,592 receipt files; mirrored via hardlinks in `/home/theobeast/.cache/bs-native-wave0/lldb-dap-23.1.7`).
- **Measured Linux version:** `LLVM 23.1.7` / `lldb version 23.1.7` / `clang version 23.1.7` / `LLD 23.1.7` (commit `6532c21545b74e8dbc62183785d397da73e2442e`); bundled support libraries `Python 3.14.11` (`libpython3.14.so.1.0`), `ncurses 6.6` (`libncurses.so.6`, `libtinfo.so.6`, `libpanel.so.6`, `libform.so.6`), `zlib 1.4` (`libz.so.1`), `xz 5.8.5` (`liblzma.so.5`), `expat 2.11.0` (`libexpat.so.1`).
- **Declared license vs. files on disk:**
  - `native/manifest.toml`: `license = "Apache-2.0-with-LLVM-exception"`, `linkage = "tool-process"`; Linux target declares `kind = "archive"` (`LLVM-23.1.7-Linux-X64.tar.xz` only) and `license_files = ["include/llvm/Support/LICENSE.TXT"]`.
  - `build-receipt.json`: `Apache-2.0 WITH LLVM-exception AND Zlib AND MIT AND 0BSD AND Python-2.0 AND LicenseRef-ncurses`; `sources` = 6 archives (`LLVM-23.1.7-Linux-X64.tar.xz`, `zlib-1.4.tar.xz`, `xz-5.8.5.tar.xz`, `expat-2.11.0.tar.xz`, `ncurses-6.6.tar.gz`, `Python-3.14.11.tar.xz`).
  - **License files actually present (7 files):**
    - `include/llvm/Support/LICENSE.TXT` (303 B — pointer stub only: *"Part of the LLVM Project, under the Apache License v2.0 with LLVM Exceptions. See https://llvm.org/LICENSE.txt for license information."*; **no full Apache-2.0 / LLVM-exception text is present in the staged SDK**)
    - `share/licenses/Python.txt` (13,804 B — PSF / Python-2.0)
    - `share/licenses/Python-components.rst` (60,039 B — Python bundled component notices)
    - `share/licenses/ncurses.txt` (1,447 B — MIT/X11-style ncurses notice, Copyright Thomas E. Dickey / FSF)
    - `share/licenses/expat.txt` (1,144 B — MIT)
    - `share/licenses/liblzma.txt` (607 B — 0BSD)
    - `share/licenses/zlib.txt` (1,002 B — Zlib)
  - **Disagreements:** (1) Manifest Linux target claims `kind = "archive"` with only LLVM's archive, whereas the staged Linux SDK actually compiles and bundles 5 additional shared runtime dependencies (Python, ncurses, zlib, xz, expat) with 6 additional license files. (2) `include/llvm/Support/LICENSE.TXT` is only a 303-byte pointer stub without the full Apache-2.0 + LLVM-exception license text.
- **Recorded configure / build flags (`build-receipt.json`):**
  - LLVM: `prebuilt=official-llvm-release`, `archive=LLVM-23.1.7-Linux-X64.tar.xz`, `extract=tar -xJf --strip-components=1`.
  - `ncurses 6.6`: `--with-shared --without-normal --without-debug --disable-widec --with-termlib --with-versioned-syms --without-cxx-binding --without-ada --without-progs --without-manpages --with-default-terminfo-dir=/usr/share/terminfo`.
  - `Python 3.14.11`: `MODULE_BUILDTYPE=static --enable-shared --without-static-libpython --without-ensurepip --with-system-expat --without-readline` (excluding `_bz2 _zstd _dbm _gdbm _ctypes _curses _curses_panel _sqlite3 _ssl _hashlib _uuid _tkinter`).
  - `zlib 1.4` / `xz 5.8.5` / `expat 2.11.0`: shared only, tools/tests/docs off.
- **Dynamic libraries loaded (`readelf -d` `NEEDED` & `ldd`, 280 ELFs total across the full LLVM/Clang/MLIR/Flang/LLDB toolchain):**
  - `RUNPATH`: `$ORIGIN/../lib:$ORIGIN/../lib/x86_64-unknown-linux-gnu` (LLVM/LLDB binaries and libs), `$ORIGIN` (bundled Python/ncurses/zlib/xz/expat).
  - `bin/lldb-dap` & `bin/lldb`: `liblldb.so.23.1`, `libz.so.1`, `liblzma.so.5`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1`, `libc.so.6`, `ld-linux-x86-64.so.2`.
  - `lib/liblldb.so.23.1.7` (`SONAME: liblldb.so.23.1`): `libpython3.14.so.1.0`, `libpanel.so.6`, `libncurses.so.6`, `libtinfo.so.6`, `libform.so.6`, `libz.so.1`, `liblzma.so.5`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1`, `libc.so.6`, `ld-linux-x86-64.so.2`.
  - `bin/lldb-server`: `libpanel.so.6`, `libncurses.so.6`, `libtinfo.so.6`, `libform.so.6`, `libz.so.1`, `liblzma.so.5`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1`, `libc.so.6`, `ld-linux-x86-64.so.2`.
  - `lib/libpython3.14.so.1.0`: `libm.so.6`, `libz.so.1`, `liblzma.so.5`, `libexpat.so.1`, `libc.so.6`, `ld-linux-x86-64.so.2`.
  - `bin/clang-23` / `bin/lld`: `libz.so.1`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1`, `libc.so.6`, `ld-linux-x86-64.so.2`.
  - **Host system libraries resolved by `ldd`:** `libc.so.6`, `libm.so.6`, `libstdc++.so.6`, `libgcc_s.so.1` (for `lldb-dap`/`lldb`/`liblldb`/`clang`/`lld`; across all 280 LLVM/Flang/MLIR ELFs, receipt also lists `libatomic.so.1` and `libquadmath.so.0`). Zero unresolved entries.
- **Windows facts (from repo files only; not measured on this host):**
  - `native/manifest.toml`: pins `llvm-mingw-20261202-ucrt-x86_64.zip` (`23.1.7-llvm-mingw-20261202`, `Apache-2.0-with-LLVM-exception`, `LICENSE.TXT`, `exclude_globs` stripping `busybox/*`, `share/make/*`, `aarch64`/`armv7`/`i686`/`arm64ec` cross-targets; `required_paths`: `lldb-dap.exe`, `liblldb.dll`, `lldb.exe`, `clang++.exe`, `ld.lld.exe`, `libLLVM-23.dll`, `libc++.dll`, `libunwind.dll`).
  - `platform/color/native/build_bridge.py`: also uses `lldb-dap/bin/clang++.exe` (and copies `libc++.dll` / `libunwind.dll` if missing) to compile the Windows OCIO bridge.

---

### 2.10 Note on the 10th Manifest Package: `openusd-fixtures`

Although `openusd-fixtures` is a scene fixture rather than a binary SDK, it is staged at `/home/theobeast/.cache/bs-native-wave0/openusd-fixtures` (234 files, 0 ELFs). `native/manifest.toml` and `THIRD_PARTY_NOTICES.md` declare `license = "TOST-1.0"`, whereas the staged `LICENSE.txt` (10,855 B) is the **Pixar USD Kitchen Asset End User License Agreement** (non-commercial personal testing only, redistribution restricted). This confirms the P0 finding in `REPLACEMENT-PLAN.md`.

---

## 3. Implications for RW1 (Evidence Handoff)

1. **`proj-gdal` (Z1/Z2):** Removing GEOS on Linux requires rebuilding GDAL with `-DGDAL_USE_GEOS=OFF` (cannot delete `libgeos_c.so.1` from the current SDK because `libgdal.so.39` directly requires it). Update manifest Linux `sources` and `license_files` to cover `zstd`, `zlib`, `xz`, `expat`, and an explicit SQLite public-domain notice.
2. **`occt` (C1):** Linux OCCT already drops FreeImage (`-DUSE_FREEIMAGE=OFF`), but `libTKDESTEP.so.8.0 → libTKXCAF.so.8.0 → libTKService.so.8.0` pulls `libfontconfig.so.1`, `libfreetype.so.6`, `libexpat.so.1`, `libz.so.1`, and host `libX11.so.6` into the headless STEP bridge. RW1 should test whether a minimal OCCT build with `-DUSE_FREETYPE=OFF` (and without X11/fontconfig) satisfies STEP/modeling tests on both Linux and Windows (where conda-forge also pulls FreeImage + `libraw` LGPL-2.1-only).
3. **`ffmpeg-lgpl` (V1):** Linux `ffmpeg-lgpl` is verified zero-GPL (`--disable-gpl`, `--disable-libx264`, `--disable-libx265`, `--disable-libxvid`) with clean `RUNPATH`, but bundles `libopenh264.so.8` (built from source without Cisco's binary patent license), software H.264/HEVC/VVC/AAC decoders, and undeclared `zlib`/`liblzma` runtime deps. Windows still carries both the Chocolatey GPL workflow fallback and stale `DEPENDENCIES.md` prose.
4. **`openusd-native` (K3/I3):** Linux staged OpenUSD is cleanly Python-free, MaterialX-free, and `JSON_checker`-free, using private `pxr::rapidjson` (MIT) inside `libusd_js.so`. Align manifest and `build-receipt.json` license metadata (`oneTBB.txt`, embedded third-party notices, and scoping/removing the `JSON` SPDX token where `bin/jsonchecker/` is absent).
5. **Manifest / notice hygiene (I3):** Fix the broken Linux path in `oidn` (`share/doc/OpenImageDenoise/third-party-programs-oneTBB.txt` → `doc/third-party-programs-oneTBB.txt`), add full Apache-2.0-with-LLVM-exception text and bundled support-library notices for Linux `lldb-dap`, add a Linux target (or explicit tracking) for `sdl3` and list `sdl3` in `THIRD_PARTY_NOTICES.md`, and reconcile `zlib`/`expat` entries across `ffmpeg-lgpl`, `occt`, `proj-gdal`, and `opencolorio`.

---

## 4. Reproducible Verification Commands

All commands below are strictly read-only and were executed from the repository root against `/home/theobeast/.local/share/broadsword-sdk` and `/home/theobeast/.cache/bs-native-wave0`:

```bash
# 1. Inspect build-receipt.json metadata (versions, sources, configure_flags, licenses)
python3 -c '
import json, glob
for p in sorted(glob.glob("/home/theobeast/.local/share/broadsword-sdk/*/build-receipt.json")):
    d = json.loads(open(p).read())
    print(d["package"], d["version"], "|", d["license"], "|", d["linkage"])
    print("  sources:", [s["name"] for s in d.get("sources", [])])
    print("  configure_flags:", d.get("configure_flags"))
'

# 2. Cross-check native/manifest.toml license_files and required_paths on disk
python3 -c '
import pathlib, tomllib
mf = tomllib.loads(pathlib.Path("native/manifest.toml").read_text())
sdk = pathlib.Path("/home/theobeast/.local/share/broadsword-sdk")
w0 = pathlib.Path("/home/theobeast/.cache/bs-native-wave0")
for pkg in mf["packages"]:
    t = pkg.get("targets", {}).get("linux-x86_64")
    if t:
        d = sdk / t.get("install_prefix", f"{pkg[\"id\"]}-{t.get(\"version\", pkg[\"version\"])}-linux-x86_64")
        lfs = t.get("license_files", pkg.get("license_files", []))
    elif pkg["id"] == "sdl3":
        d, lfs = sdk / "sdl3-3.4.22-linux-x86_64", pkg.get("license_files", [])
    else:
        d, lfs = w0 / pathlib.Path(pkg["rel_dir"]).name, pkg.get("license_files", [])
    missing = [lf for lf in lfs if not (d / lf).exists()]
    print(pkg["id"], "dir=", d, "missing_license_files=", missing)
'

# 3. FFmpeg version, build flags, license, codecs, encoders, and ELF dependencies
FF=/home/theobeast/.local/share/broadsword-sdk/ffmpeg-lgpl-9.1-linux-x86_64
"$FF/bin/ffmpeg" -version
"$FF/bin/ffmpeg" -buildconf
"$FF/bin/ffmpeg" -L
"$FF/bin/ffprobe" -version
"$FF/bin/ffmpeg" -hide_banner -encoders
"$FF/bin/ffmpeg" -hide_banner -hwaccels
readelf -d "$FF/lib/libavcodec.so.63.24.100" | grep -E 'NEEDED|SONAME|RUNPATH'
ldd "$FF/bin/ffmpeg" "$FF/lib/libavcodec.so.63.24.100"

# 4. GDAL / PROJ / GEOS check
PG=/home/theobeast/.local/share/broadsword-sdk/proj-gdal-9.9.0-3.13.3-linux-x86_64
"$PG/bin/gdalinfo" --version
"$PG/bin/geos-config" --version
"$PG/bin/proj" 2>&1 | head -n 2
readelf -d "$PG/lib/libgdal.so.39" | grep -E 'NEEDED|SONAME|RUNPATH'
ldd "$PG/lib/libgdal.so.39"
cat "$PG/lib/pkgconfig/gdal.pc"
grep -rn -i geos "$PG/lib/cmake/gdal/"

# 5. OCCT FreeImage / fontconfig / bridge transitive dependency check
OCCT=/home/theobeast/.local/share/broadsword-sdk/occt-8.0.2-linux-x86_64
grep -E 'OpenCASCADE_WITH_' "$OCCT/lib/cmake/opencascade/OpenCASCADEConfig.cmake"
readelf -d "$OCCT/lib/libTKService.so.8.0.2" | grep -E 'NEEDED|SONAME|RUNPATH'
ldd "$OCCT/lib/libTKService.so.8.0.2"
readelf -d /home/theobeast/.cache/bs-native-wave0/bridges/occt/libocct_c_bridge.so | grep -E 'NEEDED|RUNPATH'
LD_LIBRARY_PATH="$OCCT/lib" ldd /home/theobeast/.cache/bs-native-wave0/bridges/occt/libocct_c_bridge.so

# 6. OpenUSD JSON parser (RapidJSON vs JSON_checker) and library checks
USD=/home/theobeast/.local/share/broadsword-sdk/openusd-native-26.08-linux-x86_64
find "$USD" -iname '*json*' -o -path '*/base/js/*' | sort
nm -DC "$USD/lib/libusd_js.so" | grep -iE 'rapidjson|json|checker' | head -n 40
grep -rn -iE 'jsonchecker|JSON_checker|not evil' "$USD"
readelf -d "$USD/lib/libusd_usd.so" "$USD/lib/libusd_js.so" | grep -E 'File:|NEEDED|RUNPATH'
ldd "$USD/lib/libusd_usd.so"

# 7. OpenColorIO, OIDN, SDL3, CLAP, and LLDB-DAP checks
OCIO=/home/theobeast/.local/share/broadsword-sdk/opencolorio-2.6.0-linux-x86_64
readelf -d "$OCIO/lib/libOpenColorIO.so.2.6.0" | grep -E 'NEEDED|SONAME|RUNPATH'
ldd "$OCIO/lib/libOpenColorIO.so.2.6.0"

OIDN=/home/theobeast/.local/share/broadsword-sdk/oidn-2.5.1-linux-x86_64
find "$OIDN" -maxdepth 4 | sort
readelf -d "$OIDN/lib/libOpenImageDenoise.so.2.5.1" "$OIDN/lib/libOpenImageDenoise_device_cpu.so.2.5.1" | grep -E 'File:|NEEDED|RUNPATH'
ldd "$OIDN/lib/libOpenImageDenoise.so.2.5.1" "$OIDN/lib/libOpenImageDenoise_device_cpu.so.2.5.1"

SDL=/home/theobeast/.local/share/broadsword-sdk/sdl3-3.4.22-linux-x86_64
readelf -d "$SDL/lib/libSDL3.so.0.4.22" | grep -E 'NEEDED|SONAME|RUNPATH'
ldd "$SDL/lib/libSDL3.so.0.4.22"
strings "$SDL/lib/libSDL3.so.0.4.22" | grep -E '^lib[A-Za-z0-9_.+-]+\.so(\.[0-9]+)*$' | sort -u

cat /home/theobeast/.cache/bs-native-wave0/clap-1.2.11/include/clap/version.h

LD=/home/theobeast/.local/share/broadsword-sdk/lldb-dap-23.1.7-linux-x86_64
"$LD/bin/lldb-dap" --version
"$LD/bin/lldb" --version
readelf -d "$LD/bin/lldb-dap" "$LD/lib/liblldb.so.23.1.7" "$LD/lib/libpython3.14.so.1.0" | grep -E 'File:|NEEDED|RUNPATH'
ldd "$LD/bin/lldb-dap" "$LD/lib/liblldb.so.23.1.7"
```
