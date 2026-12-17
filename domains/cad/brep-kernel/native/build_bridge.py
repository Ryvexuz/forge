#!/usr/bin/env python3
"""Reproducible build script for Broadsword's OCCT 8.0.2 C-ABI bridge (`broadsword_occt` / `libocct_c_bridge.so`).

Zero hardcoded compiler, SDK, or absolute repository paths.
Links ONLY dynamically against the minimal 18-library unmodified LGPL-2.1 OCCT modeling + mesh + STEP subset.
Linux uses `forge.toml` / `FORGE_OCCT_DIR` / `FORGE_NATIVE_ROOT` precedence and builds `libocct_c_bridge.so`
in `bridges/occt` beside the SDK (never inside the SDK). `FORGE_OCCT_BRIDGE_DIR` or `--output-dir` overrides
that with a Forge-relative path.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile

OCCT_LIBS = (
    "TKernel",
    "TKMath",
    "TKG2d",
    "TKG3d",
    "TKGeomBase",
    "TKBRep",
    "TKGeomAlgo",
    "TKTopAlgo",
    "TKPrim",
    "TKBO",
    "TKBool",
    "TKShHealing",
    "TKFillet",
    "TKOffset",
    "TKMesh",
    "TKXSBase",
    "TKDE",
    "TKDESTEP",
)


def _strip_comment(line: str) -> str:
    in_quote = False
    for idx, ch in enumerate(line):
        if ch == '"':
            in_quote = not in_quote
        elif ch == "#" and not in_quote:
            return line[:idx]
    return line


def _parse_flat_toml(path: Path) -> dict[str, str]:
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


def _validate_relative(raw: str, source: str) -> Path:
    if not raw or not raw.strip():
        raise RuntimeError(f"empty relative path from {source}")
    if "\0" in raw or raw.startswith("/") or raw.startswith("\\"):
        raise RuntimeError(f"invalid relative path {raw!r} from {source}")
    if len(raw) >= 2 and raw[0].isalpha() and raw[1] == ":":
        raise RuntimeError(f"drive prefix forbidden in {raw!r} from {source}")
    parts = [p for p in raw.replace("\\", "/").split("/") if p and p != "."]
    if ".." in parts or not parts:
        raise RuntimeError(f"traversal forbidden in {raw!r} from {source}")
    return Path(*parts)


def find_config(start: Path, name: str) -> Path:
    for anc in (start, *start.parents):
        cand = anc / name
        if not cand.is_file():
            continue
        if any(
            _strip_comment(line).strip() == "[crate]"
            for line in cand.read_text(encoding="utf-8").splitlines()
        ):
            continue
        return cand
    raise RuntimeError(f"could not locate {name} walking up from {start}")


def resolve_under_root(root: Path, source: str, raw: str) -> Path:
    rel = _validate_relative(raw, source)
    root_resolved = root.resolve()
    resolved = (root_resolved / rel).resolve()
    if resolved != root_resolved and root_resolved not in resolved.parents:
        raise RuntimeError(f"resolved path {resolved} escapes root {root_resolved}")
    return resolved


def linux_occt_dir(config: Path) -> Path:
    for name in ("FORGE_OCCT_DIR", "BROADSWORD_OCCT_DIR"):
        if override := os.environ.get(name):
            return resolve_under_root(config.parent, name, override)
    if native_root := os.environ.get("FORGE_NATIVE_ROOT"):
        if not native_root.strip():
            raise RuntimeError("empty FORGE_NATIVE_ROOT")
        root = Path(native_root.strip()).absolute()
        candidates = (
            "occt-8.0.2",
            "occt-8.0.2-linux-x86_64",
            "shared/native/occt-8.0.2",
            "shared/native/occt-8.0.2-linux-x86_64",
        )
        package = next((cand for cand in candidates if (root / cand).is_dir()), None)
        if package is None:
            package = "shared/native/occt-8.0.2" if (root / "shared/native").is_dir() else "occt-8.0.2"
        return resolve_under_root(root, "FORGE_NATIVE_ROOT", package)
    entries = _parse_flat_toml(config)
    raw = entries.get("native_occt_dir")
    if not raw:
        raise RuntimeError(f"missing `native_occt_dir` in {config}")
    return resolve_under_root(config.parent, "native_occt_dir", raw)


def discover_occt_root(start_dir: Path) -> tuple[Path, Path]:
    for ancestor in [start_dir, *start_dir.parents]:
        candidate = ancestor / "broadsword.toml"
        if not candidate.is_file():
            continue
        entries = _parse_flat_toml(candidate)
        if "native_occt_dir" in entries or "root" in entries:
            root = candidate.parent.resolve()
            override = os.environ.get("BROADSWORD_OCCT_DIR", "").strip()
            if override:
                rel = _validate_relative(override, "BROADSWORD_OCCT_DIR")
            elif "native_occt_dir" in entries:
                rel = _validate_relative(entries["native_occt_dir"], "broadsword.toml:native_occt_dir")
            else:
                raise RuntimeError(f"missing `native_occt_dir` in {candidate}")
            occt_root = (root / rel).resolve()
            try:
                occt_root.relative_to(root)
            except ValueError as exc:
                raise RuntimeError(f"OCCT path {occt_root} escapes root {root}") from exc
            return root, occt_root
    raise RuntimeError(f"could not find orchestration broadsword.toml above {start_dir}")


def _find_vswhere() -> Path:
    candidates: list[Path] = []
    which = shutil.which("vswhere")
    if which:
        candidates.append(Path(which))
    for env_key in ("ProgramFiles(x86)", "ProgramFiles"):
        base = os.environ.get(env_key)
        if base:
            candidates.append(Path(base) / "Microsoft Visual Studio" / "Installer" / "vswhere.exe")
    for path in candidates:
        if path.is_file():
            return path
    raise RuntimeError("vswhere.exe not found; install Visual Studio Build Tools (vc14 ABI)")


def _discover_msvc_env() -> dict[str, str]:
    vswhere = _find_vswhere()
    cmd = [
        str(vswhere),
        "-all",
        "-products",
        "*",
        "-requires",
        "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
        "-format",
        "json",
    ]
    res = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=True,
    )
    installs = json.loads(res.stdout or "[]")
    if not installs:
        raise RuntimeError("vswhere.exe found no Visual Studio installation with VC x64 tools")

    # Prefer BuildTools (matching VS 2022/18 BuildTools vc14 ABI), else latest installation.
    def _sort_key(item: dict) -> tuple[int, str]:
        pid = str(item.get("productId", ""))
        is_bt = 1 if "BuildTools" in pid else 0
        ver = str(item.get("installationVersion", ""))
        return (is_bt, ver)

    installs.sort(key=_sort_key, reverse=True)
    vcvars = None
    for item in installs:
        inst_path = item.get("installationPath")
        if not inst_path:
            continue
        candidate = Path(inst_path) / "VC" / "Auxiliary" / "Build" / "vcvarsall.bat"
        if candidate.is_file():
            vcvars = candidate
            break
    if vcvars is None:
        raise RuntimeError("vcvarsall.bat not found in any Visual Studio installation")

    with tempfile.TemporaryDirectory(prefix="bsw_vcvars_") as tmp_dir:
        wrapper = Path(tmp_dir) / "probe_env.cmd"
        wrapper.write_text(f'@echo off\ncall "{vcvars}" amd64 >nul || exit /b 1\nset\n', encoding="utf-8")
        probe = subprocess.run(
            ["cmd.exe", "/d", "/c", str(wrapper)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        if probe.returncode != 0:
            raise RuntimeError(
                f"vcvarsall.bat failed (exit {probe.returncode}): {probe.stderr.strip() or probe.stdout.strip()}"
            )
    env = os.environ.copy()
    existing_upper = {ek.upper(): ek for ek in env}
    for line in probe.stdout.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            if not k:
                continue
            upper_k = k.upper()
            old_k = existing_upper.pop(upper_k, None)
            if old_k and old_k != upper_k:
                env.pop(old_k, None)
            env[upper_k] = v
            existing_upper[upper_k] = upper_k
    return env


def _build_windows(src: Path, include_dir: Path, lib_dir: Path, bin_dir: Path, check_only: bool = False) -> Path:
    env = _discover_msvc_env()
    cl_exe = shutil.which("cl.exe", path=env.get("PATH"))
    if not cl_exe:
        raise RuntimeError("cl.exe not found after initializing vcvarsall amd64")

    out_dll = bin_dir / "broadsword_occt.dll"
    with tempfile.TemporaryDirectory(prefix="bsw_occt_build_") as tmp_str:
        tmp = Path(tmp_str)
        obj_path = tmp / "occt_c_bridge.obj"
        imp_path = tmp / "broadsword_occt.lib"
        libs = [f"{name}.lib" for name in OCCT_LIBS]
        cmd = [
            cl_exe,
            "/nologo",
            "/std:c++17",
            "/O2",
            "/EHsc",
            "/MD",
            "/W3",
            "/D_CRT_SECURE_NO_WARNINGS",
            f"/I{include_dir}",
            f"/Fo{obj_path}",
            str(src),
            "/link",
            "/NOLOGO",
            "/DLL",
            f"/OUT:{out_dll}",
            f"/IMPLIB:{imp_path}",
            f"/LIBPATH:{lib_dir}",
            *libs,
        ]
        print("build_bridge:", " ".join(cmd))
        if check_only:
            return out_dll
        subprocess.run(cmd, env=env, check=True)
    return out_dll


def _resolve_occt_layout(occt_root: Path) -> tuple[Path, Path, Path]:
    if (occt_root / "Library").is_dir():
        prefix = occt_root / "Library"
        include_dir = prefix / "include" / "opencascade"
        lib_dir = prefix / "lib"
        bin_dir = prefix / "bin"
    else:
        include_dir = occt_root / "include" / "opencascade"
        lib_dir = occt_root / "lib"
        bin_dir = lib_dir

    for label, p in (("include_dir", include_dir), ("lib_dir", lib_dir), ("bin_dir", bin_dir)):
        if not p.is_dir():
            raise RuntimeError(f"OCCT {label} does not exist: {p}")
    return include_dir, lib_dir, bin_dir


def _build_unix(
    occt_root: Path,
    src: Path,
    check_only: bool = False,
    output_dir: Path | None = None,
) -> Path:
    if sys.platform == "linux":
        cxx = os.environ.get("CXX") or shutil.which("c++")
        if not cxx:
            raise RuntimeError("C++ compiler (`c++`) not found on PATH")
        if output_dir is None:
            output_dir = resolve_under_root(occt_root.parent, "bridge output", "bridges/occt")
        if output_dir.resolve().is_relative_to(occt_root.resolve()):
            raise RuntimeError(f"bridge output must be outside the OCCT SDK: {output_dir}")
        out_lib = output_dir / "libocct_c_bridge.so"
        if out_lib.is_symlink() or (out_lib.exists() and out_lib.stat().st_nlink > 1):
            raise RuntimeError(f"refusing to overwrite linked bridge: {out_lib}")

        include_dir, lib_dir, _bin_dir = _resolve_occt_layout(occt_root)

        for header in ("BRepPrimAPI_MakeBox.hxx", "STEPControl_Reader.hxx"):
            hdr_path = include_dir / header
            if not hdr_path.is_file():
                raise RuntimeError(f"required OCCT header missing: {hdr_path}")

        # LGPL-2.1 compliance: link ONLY unmodified OCCT shared libraries dynamically (never static).
        runtime_libs: list[str] = []
        for name in OCCT_LIBS:
            runtime = lib_dir / f"lib{name}.so.8.0"
            if not os.path.lexists(runtime):
                runtime = lib_dir / f"lib{name}.so"
            if not runtime.is_file():
                raise RuntimeError(f"required OCCT shared library missing: {runtime}")
            runtime_libs.append(str(runtime))

        cmd = [
            cxx,
            "-std=c++17",
            "-O2",
            "-shared",
            "-fPIC",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fvisibility=hidden",
            f"-isystem{include_dir}",
            str(src),
            *runtime_libs,
            f"-Wl,-rpath-link,{lib_dir}",
            "-Wl,-z,defs",
            "-Wl,-rpath,$ORIGIN",
            "-o",
            str(out_lib),
        ]
    else:
        include_dir, lib_dir, bin_dir = _resolve_occt_layout(occt_root)
        cxx = os.environ.get("CXX") or shutil.which("c++") or shutil.which("g++") or shutil.which("clang++")
        if not cxx:
            raise RuntimeError("no C++ compiler found (checked $CXX, c++, g++, clang++)")
        ext = "dylib" if platform.system() == "Darwin" else "so"
        out_lib = (output_dir or bin_dir) / f"libbroadsword_occt.{ext}"
        rpath_flag = "-Wl,-rpath,@loader_path" if platform.system() == "Darwin" else "-Wl,-rpath,$ORIGIN"
        cmd = [
            cxx,
            "-std=c++17",
            "-O2",
            "-fPIC",
            "-shared",
            f"-I{include_dir}",
            str(src),
            f"-L{lib_dir}",
            rpath_flag,
            *[f"-l{name}" for name in OCCT_LIBS],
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


def main() -> int:
    parser = argparse.ArgumentParser(description="Build OpenCASCADE (OCCT) C-ABI bridge shared library.")
    parser.add_argument("--check", action="store_true", help="Print resolved paths and command without compiling.")
    if sys.platform == "linux":
        parser.add_argument(
            "--output-dir",
            default=os.environ.get("FORGE_OCCT_BRIDGE_DIR"),
            help="Forge-relative output (default: FORGE_OCCT_BRIDGE_DIR or bridges/occt beside the SDK).",
        )
    args = parser.parse_args()

    native_dir = Path(__file__).resolve().parent
    src = native_dir / "occt_c_bridge.cpp"
    if not src.is_file():
        raise RuntimeError(f"missing C++ bridge source: {src}")

    if sys.platform == "linux":
        config = find_config(native_dir, "forge.toml")
        output_dir = resolve_under_root(config.parent, "bridge output", args.output_dir) if args.output_dir else None
        _build_unix(linux_occt_dir(config), src, args.check, output_dir)
        return 0

    _repo_root, occt_root = discover_occt_root(native_dir)
    include_dir, lib_dir, bin_dir = _resolve_occt_layout(occt_root)

    if os.name == "nt":
        out = _build_windows(src, include_dir, lib_dir, bin_dir, args.check)
    else:
        out = _build_unix(occt_root, src, args.check)

    if not args.check and not out.is_file():
        raise RuntimeError(f"expected output missing after build: {out}")
    if not args.check:
        print(f"ok: built {out} ({out.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
