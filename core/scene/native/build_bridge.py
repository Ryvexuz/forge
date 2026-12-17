#!/usr/bin/env python3
"""
Opt-in builder for Broadsword's Pixar OpenUSD C++ C-ABI bridge (`bsw_usd_bridge.dll` / `libpxr_usd_c_bridge.so`).

Linux uses Foundation's OpenUSD directory precedence (`FORGE_OPENUSD_DIR`, `FORGE_NATIVE_ROOT`,
`forge.toml`, or read-only `BROADSWORD_SDK_PREFIX` fallback) and builds `libpxr_usd_c_bridge.so`
in `bridges/openusd-native` outside the SDK so hardlinked SDKs are never mutated.
`FORGE_OPENUSD_BRIDGE_DIR` or `--output-dir` overrides that with a Forge-relative path.

Windows fetches the pinned, SHA256-verified, zero-GPL headless C++ OpenUSD 26.08 SDK subset
from conda-forge/win-64 (`openusd`, `tbb`, `tbb-devel`, `libmaterialx`, `libopensubdiv`),
bundles the local Python 3.13 runtime (`python313.dll`, headers, import lib), and compiles
`pxr_usd_c_bridge.cpp` with MSVC (`cl.exe`) against `bsw_usd_c_abi.h`.

Never invoked automatically by `cargo build` or `cargo test`; default pure-Rust builds
remain zero-C++-dependency.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import urllib.request
import zipfile

CONDA_PKGS = [
    {
        "name": "openusd",
        "url": "https://conda.anaconda.org/conda-forge/win-64/openusd-26.08-py313hba7eaf8_3.conda",
        "sha256": "b2a367d2caf253ca62d11ced54ef3f00b5479f97b988a9a3fd7e55f44ab1f64e",
        "license": "TOST-1.0 AND Apache-2.0 AND MIT AND BSD-2-Clause AND BSD-3-Clause AND JSON AND BSL-1.0",
    },
    {
        "name": "tbb",
        "url": "https://conda.anaconda.org/conda-forge/win-64/tbb-2023.2.0-hdd624b6_0.conda",
        "sha256": "9942aa1c88b823753e50d24ef3c860ef13a90ac67e66f6fa5b5eb07c702d9bc6",
        "license": "Apache-2.0",
    },
    {
        "name": "tbb-devel",
        "url": "https://conda.anaconda.org/conda-forge/win-64/tbb-devel-2023.2.0-hdd624b6_0.conda",
        "sha256": "532f1ad4c71404479b6dedb7044e42c31f1cda9cabb9bebc7d31de3b512a4559",
        "license": "Apache-2.0",
    },
    {
        "name": "libmaterialx",
        "url": "https://conda.anaconda.org/conda-forge/win-64/libmaterialx-1.39.5-he7359fe_0.conda",
        "sha256": "5842fb201b0c9b983e4eb3a0f4ef69227b205e9683b48a6d7c87dbc6d49f104a",
        "license": "Apache-2.0 AND MIT",
    },
    {
        "name": "libopensubdiv",
        "url": "https://conda.anaconda.org/conda-forge/win-64/libopensubdiv-3.7.0-hd74cc32_1.conda",
        "sha256": "d16dfd654f1c051d51a46eaec821fe766ee02e4055da5a98f866773c1e77841a",
        "license": "Pixar",
    },
]

LINK_LIBS = [
    "usd_usd.lib",
    "usd_usdGeom.lib",
    "usd_usdLux.lib",
    "usd_usdShade.lib",
    "usd_usdSkel.lib",
    "usd_sdf.lib",
    "usd_tf.lib",
    "usd_vt.lib",
    "usd_gf.lib",
    "usd_plug.lib",
    "usd_ar.lib",
    "usd_python.lib",
    "python313.lib",
]

LINUX_LINK_LIBS = (
    "libusd_usd.so",
    "libusd_usdGeom.so",
    "libusd_usdLux.so",
    "libusd_usdShade.so",
    "libusd_usdSkel.so",
    "libusd_sdf.so",
    "libusd_tf.so",
    "libusd_vt.so",
    "libusd_gf.so",
    "libusd_plug.so",
    "libusd_ar.so",
)

LINUX_BRIDGE_SUBDIR = "bridges/openusd-native"
LINUX_SDK_PACKAGE_DIR = "openusd-26.08"
LINUX_SDK_PREFIX_DIR = "openusd-native-26.08-linux-x86_64"


def _strip_comment(line: str) -> str:
    in_quote = False
    for idx, ch in enumerate(line):
        if ch == '"':
            in_quote = not in_quote
        elif ch == "#" and not in_quote:
            return line[:idx]
    return line


def _parse_flat_toml(path: pathlib.Path) -> dict[str, str]:
    entries: dict[str, str] = {}
    for raw_line in path.read_text(encoding="utf-8").splitlines():
        line = _strip_comment(raw_line).strip()
        if not line or "=" not in line:
            continue
        key, val = line.split("=", 1)
        key = key.strip()
        val = val.strip()
        if len(val) >= 2 and val.startswith('"') and val.endswith('"'):
            entries[key] = val[1:-1]
    return entries


def _validate_relative(raw: str, source: str) -> pathlib.Path:
    if not raw or not raw.strip():
        raise RuntimeError(f"empty relative path from {source}")
    if "\0" in raw or raw.startswith("/") or raw.startswith("\\"):
        raise RuntimeError(f"invalid relative path {raw!r} from {source}")
    if len(raw) >= 2 and raw[0].isalpha() and raw[1] == ":":
        raise RuntimeError(f"drive prefix forbidden in {raw!r} from {source}")
    parts = [p for p in raw.replace("\\", "/").split("/") if p and p != "."]
    if ".." in parts or not parts:
        raise RuntimeError(f"traversal forbidden in {raw!r} from {source}")
    return pathlib.Path(*parts)


def _validate_absolute_prefix(source: str, raw: str) -> pathlib.Path:
    trimmed = raw.strip()
    if not trimmed:
        raise RuntimeError(f"empty absolute prefix from {source}")
    if "\0" in trimmed:
        raise RuntimeError(f"NUL byte forbidden in {raw!r} from {source}")
    path = pathlib.Path(trimmed)
    if not path.is_absolute():
        raise RuntimeError(f"{source} must be an absolute directory path: {raw!r}")
    if ".." in path.parts or ".." in trimmed.replace("\\", "/").split("/"):
        raise RuntimeError(f"traversal forbidden in {raw!r} from {source}")
    return path


def find_config(start: pathlib.Path, name: str) -> pathlib.Path:
    for ancestor in (start, *start.parents):
        cand = ancestor / name
        if not cand.is_file():
            continue
        if any(
            _strip_comment(line).strip() == "[crate]"
            for line in cand.read_text(encoding="utf-8").splitlines()
        ):
            continue
        return cand
    raise RuntimeError(f"could not locate {name} walking up from {start}")


def resolve_under_root(root: pathlib.Path, source: str, raw: str) -> pathlib.Path:
    rel = _validate_relative(raw, source)
    resolved = (root / rel).resolve()
    root_resolved = root.resolve()
    if resolved != root_resolved and root_resolved not in resolved.parents:
        raise RuntimeError(f"resolved path {resolved} escapes root {root_resolved}")
    return resolved


def linux_openusd_dir(config: pathlib.Path) -> tuple[pathlib.Path, bool]:
    """Resolve the Linux OpenUSD SDK root and whether default output sits beside it."""
    for name in ("FORGE_OPENUSD_DIR", "BROADSWORD_OPENUSD_DIR"):
        if override := os.environ.get(name):
            return resolve_under_root(config.parent, name, override), True

    if native_root := os.environ.get("FORGE_NATIVE_ROOT"):
        if not native_root.strip():
            raise RuntimeError("empty FORGE_NATIVE_ROOT")
        root = pathlib.Path(native_root.strip()).absolute()
        for candidate in (
            LINUX_SDK_PACKAGE_DIR,
            f"shared/native/{LINUX_SDK_PACKAGE_DIR}",
            LINUX_SDK_PREFIX_DIR,
        ):
            if (root / candidate).is_dir():
                return resolve_under_root(root, "FORGE_NATIVE_ROOT", candidate), True
        package = (
            f"shared/native/{LINUX_SDK_PACKAGE_DIR}"
            if (root / "shared/native").is_dir()
            else LINUX_SDK_PACKAGE_DIR
        )
        return resolve_under_root(root, "FORGE_NATIVE_ROOT", package), True

    entries = _parse_flat_toml(config)
    raw = entries.get("native_openusd_dir")
    if not raw:
        raise RuntimeError(f"missing `native_openusd_dir` in {config}")
    configured = resolve_under_root(config.parent, "native_openusd_dir", raw)
    if configured.is_dir():
        return configured, True

    sdk_prefix_env = os.environ.get("BROADSWORD_SDK_PREFIX", "").strip()
    sdk_prefix_root = (
        _validate_absolute_prefix("BROADSWORD_SDK_PREFIX", sdk_prefix_env)
        if sdk_prefix_env
        else (pathlib.Path.home() / ".local" / "share" / "broadsword-sdk").absolute()
    )
    if (sdk_prefix_root / LINUX_SDK_PREFIX_DIR).is_dir():
        return (
            resolve_under_root(sdk_prefix_root, "BROADSWORD_SDK_PREFIX", LINUX_SDK_PREFIX_DIR),
            False,
        )

    return configured, True


def find_tbb_include_dir(openusd_dir: pathlib.Path) -> pathlib.Path:
    """Locate bundled oneTBB headers needed by OpenUSD public headers (`tf/diagnosticMgr.h`).

    Always returns the resolved directory containing `tbb/enumerable_thread_specific.h`
    or raises `RuntimeError` so compilation never silently falls back to `/usr/include/tbb`.
    """
    marker = pathlib.Path("tbb/enumerable_thread_specific.h")
    sdk_include = openusd_dir / "include"
    if (sdk_include / marker).is_file():
        return sdk_include.resolve()

    candidates = [openusd_dir.parent / "tools" / "include"]
    sdk_prefix_env = os.environ.get("BROADSWORD_SDK_PREFIX", "").strip()
    if sdk_prefix_env:
        prefix = _validate_absolute_prefix("BROADSWORD_SDK_PREFIX", sdk_prefix_env)
        candidates.append(prefix / "tools" / "include")
    else:
        candidates.append(
            (pathlib.Path.home() / ".local" / "share" / "broadsword-sdk" / "tools" / "include").absolute()
        )
    for cand in candidates:
        if (cand / marker).is_file():
            return cand.resolve()
    searched = ", ".join(str(c) for c in (sdk_include, *candidates))
    raise RuntimeError(
        f"bundled oneTBB headers ({marker}) not found (searched: {searched}); "
        "refusing to fall back to system /usr/include/tbb"
    )


def build_unix(
    openusd_dir: pathlib.Path,
    src_cpp: pathlib.Path,
    check_only: bool,
    output_dir: pathlib.Path | None = None,
    *,
    default_output_root: pathlib.Path | None = None,
) -> pathlib.Path:
    cxx = os.environ.get("CXX") or shutil.which("c++")
    if not cxx:
        raise RuntimeError("C++ compiler (`c++`) not found on PATH")

    include_dir = openusd_dir / "include"
    lib_dir = openusd_dir / "lib"
    native_dir = src_cpp.parent
    header = native_dir / "bsw_usd_c_abi.h"
    if not header.is_file():
        raise RuntimeError(f"missing bridge header {header}")

    if sys.platform == "linux":
        if output_dir is None:
            base = default_output_root if default_output_root is not None else openusd_dir.parent
            output_dir = resolve_under_root(base, "bridge output", LINUX_BRIDGE_SUBDIR)
        if output_dir.resolve().is_relative_to(openusd_dir.resolve()):
            raise RuntimeError(f"bridge output must be outside the OpenUSD SDK: {output_dir}")
        out_lib = output_dir / "libpxr_usd_c_bridge.so"
        if out_lib.is_symlink() or (out_lib.exists() and out_lib.stat().st_nlink > 1):
            raise RuntimeError(f"refusing to overwrite linked bridge: {out_lib}")
        required_artifacts = [
            include_dir / "pxr/usd/usd/stage.h",
            lib_dir / "usd/plugInfo.json",
            *(lib_dir / lib for lib in LINUX_LINK_LIBS),
        ]
        for artifact in required_artifacts:
            if not artifact.is_file():
                raise RuntimeError(f"required OpenUSD artifact missing: {artifact}")
        link_flags = [*(str(lib_dir / lib) for lib in LINUX_LINK_LIBS)]
        tbb_lib = next(
            (lib_dir / name for name in ("libtbb.so.12", "libtbb.so") if (lib_dir / name).is_file()),
            None,
        )
        if tbb_lib is None:
            raise RuntimeError(f"required bundled TBB shared library missing under {lib_dir}")
        link_flags.append(str(tbb_lib))
        link_flags.extend(
            [
                "-ldl",
                f"-Wl,-rpath-link,{lib_dir}",
                "-Wl,-z,defs",
            ]
        )
        rpath_flag = "-Wl,-rpath,$ORIGIN"
    else:
        ext = ".dylib" if sys.platform == "darwin" else ".so"
        out_lib = (output_dir or lib_dir) / f"libbsw_usd_bridge{ext}"
        rpath_flag = "-Wl,-rpath,@loader_path" if sys.platform == "darwin" else "-Wl,-rpath,$ORIGIN"
        link_flags = [f"-L{lib_dir}", *(f"-l{lib[3:-3]}" for lib in LINUX_LINK_LIBS)]

    extra_includes: list[str] = []
    if sys.platform == "linux":
        tbb_include = find_tbb_include_dir(openusd_dir)
        if tbb_include != include_dir.resolve():
            extra_includes.extend(["-isystem", str(tbb_include)])

    cmd = [
        cxx,
        "-std=c++17",
        "-O2",
        "-shared",
        "-fPIC",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-Wno-deprecated",
        "-fvisibility=hidden",
        "-isystem",
        str(include_dir),
        *extra_includes,
        f"-I{native_dir}",
        str(src_cpp),
        *link_flags,
        rpath_flag,
        "-o",
        str(out_lib),
    ]
    print("build_bridge:", " ".join(cmd))
    if check_only:
        return out_lib

    if output_dir is not None:
        output_dir.mkdir(parents=True, exist_ok=True)
    proc = subprocess.run(cmd, check=False)
    if proc.returncode != 0:
        raise RuntimeError(f"c++ failed with exit code {proc.returncode}")
    if not out_lib.is_file() or out_lib.stat().st_size == 0:
        raise RuntimeError(f"bridge shared library was not produced at {out_lib}")
    print(f"built {out_lib} ({out_lib.stat().st_size} bytes)")
    return out_lib


def discover_openusd_root(start_dir: pathlib.Path) -> pathlib.Path:
    for ancestor in [start_dir, *start_dir.parents]:
        candidate = ancestor / "broadsword.toml"
        if not candidate.is_file():
            continue
        entries = _parse_flat_toml(candidate)
        if "[crate]" in candidate.read_text(encoding="utf-8"):
            continue
        if "native_openusd_dir" in entries or "root" in entries:
            root = candidate.parent.resolve()
            override = os.environ.get("BROADSWORD_OPENUSD_DIR", "").strip()
            if override:
                rel = _validate_relative(override, "BROADSWORD_OPENUSD_DIR")
            elif "native_openusd_dir" in entries:
                rel = _validate_relative(
                    entries["native_openusd_dir"], "broadsword.toml:native_openusd_dir"
                )
            else:
                raise RuntimeError(f"missing `native_openusd_dir` in {candidate}")
            sdk_root = (root / rel).resolve()
            try:
                sdk_root.relative_to(root)
            except ValueError as exc:
                raise RuntimeError(f"OpenUSD path {sdk_root} escapes root {root}") from exc
            return sdk_root
    raise RuntimeError(f"could not find orchestration broadsword.toml above {start_dir}")


def find_vcvars64() -> pathlib.Path:
    vswhere = pathlib.Path(
        r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe"
    )
    if vswhere.is_file():
        res = subprocess.run(
            [str(vswhere), "-latest", "-products", "*", "-property", "installationPath"],
            capture_output=True,
            text=True,
            check=False,
        )
        for line in res.stdout.splitlines():
            cand = pathlib.Path(line.strip()) / "VC" / "Auxiliary" / "Build" / "vcvars64.bat"
            if cand.is_file():
                return cand
    for fallback in [
        pathlib.Path(
            r"C:\Program Files (x86)\Microsoft Visual Studio\18\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
        ),
        pathlib.Path(
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat"
        ),
    ]:
        if fallback.is_file():
            return fallback
    raise FileNotFoundError("Could not locate MSVC vcvars64.bat")


def provision_sdk(sdk_dir: pathlib.Path) -> None:
    marker = sdk_dir / "Library" / "include" / "pxr" / "usd" / "usd" / "stage.h"
    if marker.is_file():
        return
    sdk_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as td:
        for pkg in CONDA_PKGS:
            req = urllib.request.Request(
                pkg["url"], headers={"User-Agent": "broadsword-usd-bridge/1.0"}
            )
            with urllib.request.urlopen(req, timeout=120) as resp:
                raw = resp.read()
            if pkg["sha256"]:
                digest = hashlib.sha256(raw).hexdigest()
                if digest != pkg["sha256"]:
                    raise RuntimeError(
                        f"SHA256 mismatch for {pkg['name']}: got {digest}, expected {pkg['sha256']}"
                    )
            zf = zipfile.ZipFile(io.BytesIO(raw))
            for member in zf.namelist():
                if member.startswith("pkg-") and member.endswith(".tar.zst"):
                    tar_path = pathlib.Path(td) / member
                    tar_path.write_bytes(zf.read(member))
                    subprocess.run(
                        ["tar", "-xf", str(tar_path), "-C", str(sdk_dir)], check=True
                    )
    py_dll = pathlib.Path(sys.base_prefix) / "python313.dll"
    if not py_dll.is_file():
        raise FileNotFoundError(f"Expected Python 3.13 runtime DLL at {py_dll}")
    shutil.copy2(py_dll, sdk_dir / "Library" / "bin" / "python313.dll")


def build_bridge(sdk_dir: pathlib.Path, out_dir: pathlib.Path) -> pathlib.Path:
    native_dir = pathlib.Path(__file__).resolve().parent
    cpp_src = native_dir / "pxr_usd_c_bridge.cpp"
    out_dir.mkdir(parents=True, exist_ok=True)

    # Ensure runtime DLLs and plugInfo.json resources sit alongside bsw_usd_bridge.dll
    sdk_bin = sdk_dir / "Library" / "bin"
    if sdk_bin.resolve() != out_dir.resolve():
        for dll in sdk_bin.glob("*.dll"):
            shutil.copy2(dll, out_dir / dll.name)
        usd_plug_src = sdk_bin / "usd"
        usd_plug_dst = out_dir / "usd"
        if usd_plug_src.is_dir():
            if usd_plug_dst.exists():
                shutil.rmtree(usd_plug_dst)
            shutil.copytree(usd_plug_src, usd_plug_dst)

    # Ensure Python 3.13 runtime DLL is adjacent to bsw_usd_bridge.dll
    staged_py_dll = sdk_dir / "python313.dll"
    out_py_dll = out_dir / "python313.dll"
    if staged_py_dll.is_file():
        if not out_py_dll.is_file() or out_py_dll.stat().st_size != staged_py_dll.stat().st_size:
            shutil.copy2(staged_py_dll, out_py_dll)
    elif not out_py_dll.is_file():
        fallback_py = pathlib.Path(sys.base_prefix) / "python313.dll"
        if not fallback_py.is_file():
            raise FileNotFoundError(
                f"Expected Python 3.13 runtime DLL at {staged_py_dll} or {fallback_py}"
            )
        shutil.copy2(fallback_py, out_py_dll)

    dll_out = out_dir / "bsw_usd_bridge.dll"
    vcvars = find_vcvars64()
    inc_usd = sdk_dir / "Library" / "include"
    inc_py = (
        sdk_dir / "include"
        if (sdk_dir / "include" / "Python.h").is_file()
        else pathlib.Path(sys.base_prefix) / "include"
    )
    lib_usd = sdk_dir / "Library" / "lib"
    lib_py = (
        sdk_dir / "libs"
        if (sdk_dir / "libs" / "python313.lib").is_file()
        else pathlib.Path(sys.base_prefix) / "libs"
    )

    with tempfile.TemporaryDirectory() as td:
        bat = pathlib.Path(td) / "build_bsw_usd.bat"
        libs_str = " ".join(LINK_LIBS)
        bat.write_text(
            "\n".join(
                [
                    "@echo off",
                    f'call "{vcvars}" >nul',
                    (
                        "cl /nologo /LD /EHsc /std:c++17 /MD /O2 /DNOMINMAX "
                        "/D_SILENCE_ALL_CXX17_DEPRECATION_WARNINGS "
                        f'/I"{inc_usd}" /I"{inc_py}" "{cpp_src}" '
                        f'/Fe:"{dll_out}" /Fo:"{td}\\\\" '
                        f'/link /LIBPATH:"{lib_usd}" /LIBPATH:"{lib_py}" {libs_str}'
                    ),
                ]
            ),
            encoding="utf-8",
        )
        res = subprocess.run(["cmd", "/c", str(bat)], capture_output=True, text=True)
        if res.returncode != 0:
            raise RuntimeError(
                f"MSVC build failed (rc={res.returncode}):\n{res.stdout}\n{res.stderr}"
            )
    return dll_out


def main() -> int:
    script_dir = pathlib.Path(__file__).resolve().parent
    src_cpp = script_dir / "pxr_usd_c_bridge.cpp"
    if not src_cpp.is_file():
        raise RuntimeError(f"missing bridge source {src_cpp}")

    if sys.platform == "linux":
        parser = argparse.ArgumentParser(
            description="Build Broadsword OpenUSD C-ABI bridge shared library."
        )
        parser.add_argument(
            "--check",
            action="store_true",
            help="Print resolved paths and command without compiling.",
        )
        parser.add_argument(
            "--output-dir",
            default=os.environ.get("FORGE_OPENUSD_BRIDGE_DIR"),
            help=(
                "Forge-relative output directory (default: FORGE_OPENUSD_BRIDGE_DIR or "
                f"{LINUX_BRIDGE_SUBDIR} beside the SDK)."
            ),
        )
        args = parser.parse_args()

        config = find_config(script_dir, "forge.toml")
        output_dir = (
            resolve_under_root(config.parent, "bridge output", args.output_dir)
            if args.output_dir
            else None
        )
        openusd_dir, beside_sdk = linux_openusd_dir(config)
        default_output_root = None
        if not beside_sdk and output_dir is None:
            entries = _parse_flat_toml(config)
            native_dir = entries.get("native_dir", "shared/native")
            default_output_root = resolve_under_root(config.parent, "native_dir", native_dir)
        build_unix(
            openusd_dir,
            src_cpp,
            args.check,
            output_dir,
            default_output_root=default_output_root,
        )
        return 0

    parser = argparse.ArgumentParser(description="Build Broadsword OpenUSD C-ABI bridge DLL")
    parser.add_argument(
        "--sdk-dir",
        type=pathlib.Path,
        default=None,
        help="Directory holding staged conda-forge OpenUSD 26.08 SDK (default: NativeLib::OpenUsd from broadsword.toml)",
    )
    parser.add_argument(
        "--out-dir",
        type=pathlib.Path,
        default=None,
        help="Output directory for bsw_usd_bridge.dll + runtime DLLs (default: <sdk-dir>/Library/bin)",
    )
    args = parser.parse_args()
    if args.sdk_dir is not None:
        sdk_dir = args.sdk_dir.resolve()
        provision_sdk(sdk_dir)
    else:
        sdk_dir = discover_openusd_root(script_dir)
        marker = sdk_dir / "Library" / "include" / "pxr" / "usd" / "usd" / "stage.h"
        if not marker.is_file():
            raise RuntimeError(
                f"OpenUSD SDK not staged at {sdk_dir}; run `python -I scripts/native_deps.py fetch openusd-native` first"
            )
    out_dir = args.out_dir.resolve() if args.out_dir else (sdk_dir / "Library" / "bin")
    dll = build_bridge(sdk_dir, out_dir)
    print(f"Built {dll} ({dll.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
