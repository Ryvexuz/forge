#!/usr/bin/env python3
"""Reproducible builder for Broadsword's OpenColorIO C-ABI bridge (`ocio_c_bridge.dll` / `.so`).

Linux uses Foundation's OCIO directory precedence and builds in bridges/opencolorio
beside the SDK. FORGE_OCIO_BRIDGE_DIR overrides that with a Forge-relative path.
Other platforms use broadsword.toml and the Windows build uses the MSYS2 clang64 ABI.
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys


def strip_comment(line: str) -> str:
    in_quote = False
    for idx, ch in enumerate(line):
        if ch == '"':
            in_quote = not in_quote
        elif ch == "#" and not in_quote:
            return line[:idx]
    return line


def parse_flat_toml(config_path: Path) -> dict[str, str]:
    entries: dict[str, str] = {}
    for line_no, raw_line in enumerate(config_path.read_text(encoding="utf-8").splitlines(), start=1):
        line = strip_comment(raw_line).strip()
        if not line:
            continue
        if "=" not in line:
            raise RuntimeError(f"invalid syntax in {config_path} line {line_no}: expected key = value")
        key, val = line.split("=", 1)
        key = key.strip()
        val = val.strip()
        if val.startswith('"') and val.endswith('"') and len(val) >= 2:
            entries[key] = val[1:-1]
    return entries


def find_config(start: Path, name: str) -> Path:
    for anc in (start, *start.parents):
        cand = anc / name
        if cand.is_file():
            return cand
    raise RuntimeError(f"could not locate {name} walking up from {start}")


def resolve_under_root(root: Path, source: str, raw: str) -> Path:
    if not raw or not raw.strip() or "\0" in raw:
        raise RuntimeError(f"invalid native path `{raw}` from {source}")
    if raw.startswith("/") or raw.startswith("\\") or (len(raw) >= 2 and raw[0].isalpha() and raw[1] == ":"):
        raise RuntimeError(f"non-relative native path `{raw}` from {source}")
    parts = [p for p in raw.replace("\\", "/").split("/") if p and p != "."]
    if any(p == ".." for p in parts) or not parts:
        raise RuntimeError(f"path traversal or empty path `{raw}` from {source}")
    resolved = (root / Path(*parts)).resolve()
    root_resolved = root.resolve()
    if resolved != root_resolved and root_resolved not in resolved.parents:
        raise RuntimeError(f"resolved path {resolved} escapes root {root_resolved}")
    return resolved


def resolve_native_dir(root: Path, entries: dict[str, str], env_var: str, config_key: str) -> Path:
    override = os.environ.get(env_var, "")
    if override:
        return resolve_under_root(root, env_var, override)
    raw = entries.get(config_key)
    if not raw:
        raise RuntimeError(f"missing `{config_key}` in broadsword.toml")
    return resolve_under_root(root, config_key, raw)


def linux_ocio_dir(config: Path) -> Path:
    for name in ("FORGE_OCIO_DIR", "BROADSWORD_OCIO_DIR"):
        if override := os.environ.get(name):
            return resolve_under_root(config.parent, name, override)
    if native_root := os.environ.get("FORGE_NATIVE_ROOT"):
        if not native_root.strip():
            raise RuntimeError("empty FORGE_NATIVE_ROOT")
        root = Path(native_root.strip()).absolute()
        package = "opencolorio-2.6.0"
        if not (root / package).is_dir() and (root / "shared/native").is_dir():
            package = f"shared/native/{package}"
        return resolve_under_root(root, "FORGE_NATIVE_ROOT", package)
    return resolve_under_root(config.parent, "native_ocio_dir", parse_flat_toml(config)["native_ocio_dir"])


def ensure_runtime_dlls(bin_dir: Path, lldb_dap_dir: Path) -> list[str]:
    copied: list[str] = []
    candidate_dirs = [
        lldb_dap_dir / "x86_64-w64-mingw32" / "bin",
        lldb_dap_dir / "bin",
    ]
    for dll_name in ("libc++.dll", "libunwind.dll"):
        target = bin_dir / dll_name
        if target.is_file():
            continue
        src = next((d / dll_name for d in candidate_dirs if (d / dll_name).is_file()), None)
        if src is None:
            raise RuntimeError(
                f"missing `{dll_name}` in {bin_dir} and could not find fallback in {candidate_dirs}"
            )
        shutil.copy2(src, target)
        copied.append(dll_name)
    return copied


def build_windows(ocio_dir: Path, lldb_dap_dir: Path, src_cpp: Path, check_only: bool) -> Path:
    clangxx = lldb_dap_dir / "bin" / "clang++.exe"
    if not clangxx.is_file():
        raise RuntimeError(f"clang++.exe not found at {clangxx}")

    prefix = ocio_dir / "clang64"
    include_dir = prefix / "include"
    import_lib = prefix / "lib" / "libOpenColorIO.dll.a"
    bin_dir = prefix / "bin"
    out_dll = bin_dir / "ocio_c_bridge.dll"

    for required in (include_dir / "OpenColorIO" / "OpenColorIO.h", import_lib, bin_dir / "libOpenColorIO_2_6.dll"):
        if not required.exists():
            raise RuntimeError(f"required OCIO artifact missing: {required}")

    copied = ensure_runtime_dlls(bin_dir, lldb_dap_dir)
    if copied:
        print(f"copied missing runtime DLL(s) into {bin_dir}: {', '.join(copied)}")

    cmd = [
        str(clangxx),
        "-std=c++17",
        "-O2",
        "-shared",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-fvisibility=hidden",
        f"-I{include_dir}",
        str(src_cpp),
        str(import_lib),
        "-o",
        str(out_dll),
    ]
    print("build_bridge:", " ".join(cmd))
    if check_only:
        return out_dll

    proc = subprocess.run(cmd, check=False)
    if proc.returncode != 0:
        raise RuntimeError(f"clang++ failed with exit code {proc.returncode}")
    if not out_dll.is_file() or out_dll.stat().st_size == 0:
        raise RuntimeError(f"bridge DLL was not produced at {out_dll}")
    print(f"built {out_dll} ({out_dll.stat().st_size} bytes)")
    return out_dll


def build_unix(ocio_dir: Path, src_cpp: Path, check_only: bool, output_dir: Path | None = None) -> Path:
    cxx = os.environ.get("CXX") or shutil.which("c++")
    if not cxx:
        raise RuntimeError("C++ compiler (`c++`) not found on PATH")

    include_dir = ocio_dir / "include"
    lib_dir = ocio_dir / "lib"
    if sys.platform == "linux":
        if output_dir is None:
            output_dir = resolve_under_root(ocio_dir.parent, "bridge output", "bridges/opencolorio")
        if output_dir.resolve().is_relative_to(ocio_dir.resolve()):
            raise RuntimeError(f"bridge output must be outside the OCIO SDK: {output_dir}")
    ext = ".dylib" if sys.platform == "darwin" else ".so"
    out_lib = (output_dir or lib_dir) / f"libocio_c_bridge{ext}"
    rpath_flag = "-Wl,-rpath,@loader_path" if sys.platform == "darwin" else "-Wl,-rpath,$ORIGIN"
    link_flags = [f"-L{lib_dir}", "-lOpenColorIO"]
    if sys.platform == "linux":
        if out_lib.is_symlink() or (out_lib.exists() and out_lib.stat().st_nlink > 1):
            raise RuntimeError(f"refusing to overwrite linked bridge: {out_lib}")
        runtime = lib_dir / "libOpenColorIO.so.2.6"
        if not os.path.lexists(runtime):
            runtime = lib_dir / "libOpenColorIO.so"
        for artifact in (include_dir / "OpenColorIO/OpenColorIO.h", runtime):
            if not artifact.is_file():
                raise RuntimeError(f"required OCIO artifact missing: {artifact}")
        link_flags = [str(runtime), "-Wl,-z,defs"]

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
        f"-I{include_dir}",
        str(src_cpp),
        *link_flags,
        rpath_flag,
        "-o",
        str(out_lib),
    ]
    print("build_bridge:", " ".join(cmd))
    if check_only:
        return out_lib

    if output_dir:
        output_dir.mkdir(parents=True, exist_ok=True)
    proc = subprocess.run(cmd, check=False)
    if proc.returncode != 0:
        raise RuntimeError(f"c++ failed with exit code {proc.returncode}")
    if not out_lib.is_file() or out_lib.stat().st_size == 0:
        raise RuntimeError(f"bridge shared library was not produced at {out_lib}")
    print(f"built {out_lib} ({out_lib.stat().st_size} bytes)")
    return out_lib


def main() -> int:
    parser = argparse.ArgumentParser(description="Build OpenColorIO C-ABI bridge shared library.")
    parser.add_argument("--check", action="store_true", help="Print resolved paths and command without compiling.")
    if sys.platform == "linux":
        parser.add_argument("--output-dir", default=os.environ.get("FORGE_OCIO_BRIDGE_DIR"),
                            help="Forge-relative output (default: FORGE_OCIO_BRIDGE_DIR or bridges/opencolorio beside the SDK).")
    args = parser.parse_args()

    script_dir = Path(__file__).resolve().parent
    src_cpp = script_dir / "ocio_c_bridge.cpp"
    if not src_cpp.is_file():
        raise RuntimeError(f"missing bridge source {src_cpp}")

    if sys.platform == "linux":
        config = find_config(script_dir, "forge.toml")
        output_dir = resolve_under_root(config.parent, "bridge output", args.output_dir) if args.output_dir else None
        build_unix(linux_ocio_dir(config), src_cpp, args.check, output_dir)
        return 0

    config_path = find_config(script_dir, "broadsword.toml")
    root = config_path.parent
    entries = parse_flat_toml(config_path)
    ocio_dir = resolve_native_dir(root, entries, "BROADSWORD_OCIO_DIR", "native_ocio_dir")

    if os.name == "nt":
        lldb_dap_dir = resolve_native_dir(root, entries, "BROADSWORD_LLDB_DAP_DIR", "native_lldb_dap_dir")
        build_windows(ocio_dir, lldb_dap_dir, src_cpp, args.check)
    else:
        build_unix(ocio_dir, src_cpp, args.check)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
