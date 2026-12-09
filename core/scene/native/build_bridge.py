#!/usr/bin/env python3
"""
Opt-in builder for Broadsword's Pixar OpenUSD C++ C-ABI bridge (`bsw_usd_bridge.dll`).

Fetches the pinned, SHA256-verified, zero-GPL headless C++ OpenUSD 26.08 SDK subset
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
        sdk_dir = discover_openusd_root(pathlib.Path(__file__).resolve().parent)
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
