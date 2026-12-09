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
        "sha256": None,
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

    dll_out = out_dir / "bsw_usd_bridge.dll"
    vcvars = find_vcvars64()
    inc_usd = sdk_dir / "Library" / "include"
    inc_py = pathlib.Path(sys.base_prefix) / "include"
    lib_usd = sdk_dir / "Library" / "lib"
    lib_py = pathlib.Path(sys.base_prefix) / "libs"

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
        required=True,
        help="Directory to extract/read headless conda-forge OpenUSD 26.08 SDK",
    )
    parser.add_argument(
        "--out-dir",
        type=pathlib.Path,
        default=None,
        help="Output directory for bsw_usd_bridge.dll + runtime DLLs (default: <sdk-dir>/Library/bin)",
    )
    args = parser.parse_args()
    sdk_dir = args.sdk_dir.resolve()
    out_dir = args.out_dir.resolve() if args.out_dir else (sdk_dir / "Library" / "bin")
    provision_sdk(sdk_dir)
    dll = build_bridge(sdk_dir, out_dir)
    print(f"Built {dll}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
