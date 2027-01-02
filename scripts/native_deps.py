"""Verify, fetch, and inspect Wave B2 wrap-first native dependencies (ADR 0003 / ADR 0005).

Python 3.13+ stdlib only (uses Python 3.14+ `compression.zstd` when available).
Zero hardcoded absolute paths.
Usage:
  python -I scripts/native_deps.py verify-manifest [--platform <target>]
  python -I scripts/native_deps.py fetch <id|all> [--force] [--include-optional]
  python -I scripts/native_deps.py status [--strict] [--platform <target>]
  python -I scripts/native_deps.py sanitize <id|all>
  python -I scripts/native_deps.py bridge-dir <id>
  python -I scripts/native_deps.py seal-bridge <id> [--artifact <path> ...]
"""

import sys

sys.dont_write_bytecode = True

import argparse
from collections.abc import Iterator, Sequence
from dataclasses import dataclass
import fnmatch
import hashlib
import importlib.util
import json
import lzma
import os
from pathlib import Path
import platform as platform_mod
import re
import shutil
import stat
import subprocess
import tarfile
import tempfile
import time
import tomllib
from urllib.error import HTTPError, URLError
from urllib.parse import urlparse
from urllib.request import Request, urlopen
import zipfile
import zlib

try:
    from compression import zstd as _stdlib_zstd
except ImportError:  # Python < 3.14
    _stdlib_zstd = None

PERMISSIVE_LICENSES = frozenset({
    "MIT",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "Apache-2.0",
    "Apache-2.0-with-LLVM-exception",
    "Zlib",
    "zlib-acknowledgement",
    "0BSD",
    "ISC",
    "HPND",
    "blessing",
    "curl",
    "bzip2-1.0.6",
    "IJG",
    "TOST-1.0",
    "MPL-1.1",
    "MPL-2.0",
    "BSL-1.0",
    "FTL",
    "FIPL-1.0",
    "JSON",
    "Python-2.0",
})

LGPL_LICENSES = frozenset({
    "LGPL-2.1",
    "LGPL-2.1-only",
    "LGPL-2.1-or-later",
    "LGPL-3.0",
    "LGPL-3.0-or-later",
})

# Test data that is not open source. Allowed only for `optional = true` packages, so `fetch all` leaves it out.
RESTRICTED_FIXTURE_LICENSES = frozenset({
    "Pixar-USD-Kitchen-Asset-EULA-NonCommercial",
})

VALID_LINKAGES = frozenset({
    "header-only",
    "dynamic-lgpl",
    "dynamic-permissive",
    "tool-process",
})

VALID_KINDS = frozenset({
    "archive",
    "source-build",
})

OPTIONAL_NATIVE_DIR_KEYS = frozenset({
    "native_openusd_dir",
    "native_oidn_dir",
    "native_sdl3_dir",
})

BROADSWORD_NATIVE_DIR_KEYS = (
    "native_ffmpeg_dir",
    "native_ocio_dir",
    "native_clap_dir",
    "native_lldb_dap_dir",
    "native_occt_dir",
    "native_proj_gdal_dir",
    "native_usd_fixtures_dir",
    "native_openusd_dir",
    "native_oidn_dir",
    "native_sdl3_dir",
)

RECEIPT_NAME = ".broadsword-native.json"
BRIDGE_RECEIPT_NAME = ".broadsword-bridge.json"
BRIDGES_SUBDIR = "bridges"
BUILD_RECEIPT_NAME = "build-receipt.json"
_HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$")
_PKG_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]*$")
_PLATFORM_RE = re.compile(r"^(?:any|(?:linux|windows|macos)-(?:x86_64|aarch64))$")
_MODE_RE = re.compile(r"^[0-7]{4}$")
_MAX_SYMLINK_HOPS = 16


class NativeDepsError(Exception):
    """Raised when manifest validation, path containment, checksum, or staging fails."""


@dataclass(frozen=True)
class ComponentSpec:
    id: str
    version: str
    license: str
    linkage: str
    url: str
    sha256: str
    strip_prefix: str = ""
    include_paths: tuple[str, ...] = ()
    exclude_paths: tuple[str, ...] = ()
    info_paths: tuple[str, ...] = ()


@dataclass(frozen=True)
class SourceSpec:
    id: str
    version: str
    license: str
    linkage: str
    url: str
    sha256: str


@dataclass(frozen=True)
class PackageSpec:
    id: str
    version: str
    license: str
    linkage: str
    url: str
    sha256: str
    rel_dir: str
    strip_prefix: str
    broadsword_key: str
    license_files: tuple[str, ...]
    required_paths: tuple[str, ...]
    include_paths: tuple[str, ...] = ()
    exclude_paths: tuple[str, ...] = ()
    info_paths: tuple[str, ...] = ()
    health_checks: tuple[tuple[str, ...], ...] = ()
    components: tuple[ComponentSpec, ...] = ()
    optional: bool = False
    platform: str = "any"
    kind: str = "archive"
    build_script: str = ""
    install_prefix: str = ""
    sources: tuple[SourceSpec, ...] = ()


@dataclass(frozen=True)
class ManifestData:
    root: Path
    native_dir: str
    native_manifest: str
    config_native_dirs: dict[str, str]
    packages: tuple[PackageSpec, ...]
    platform: str = "any"


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def host_platform() -> str:
    """Return normalized host platform target key (e.g. `linux-x86_64`, `windows-x86_64`)."""
    if os.name == "nt" or sys.platform == "win32":
        os_name = "windows"
    elif sys.platform.startswith("linux"):
        os_name = "linux"
    elif sys.platform == "darwin":
        os_name = "macos"
    else:
        os_name = sys.platform.lower()
    mach = platform_mod.machine().lower()
    arch_map = {
        "amd64": "x86_64",
        "x86_64": "x86_64",
        "x64": "x86_64",
        "arm64": "aarch64",
        "aarch64": "aarch64",
    }
    arch = arch_map.get(mach, mach or "unknown")
    return f"{os_name}-{arch}"


def validate_platform(label: str, value: object) -> str:
    if not isinstance(value, str) or not _PLATFORM_RE.match(value):
        raise NativeDepsError(
            f"{label}: invalid platform {value!r}; expected 'any' or '<linux|windows|macos>-<x86_64|aarch64>'"
        )
    return value


def sdk_prefix_root() -> Path:
    """Return root directory where local source-build scripts install SDK prefixes."""
    raw = os.environ.get("BROADSWORD_SDK_PREFIX", "").strip()
    if raw:
        return Path(raw).expanduser()
    return Path.home() / ".local" / "share" / "broadsword-sdk"


def validate_relative_path(label: str, value: str, *, allow_empty: bool = False) -> str:
    """Reject empty (unless allow_empty), .., drive prefixes, leading /, \\, and control chars."""
    if not isinstance(value, str):
        raise NativeDepsError(f"{label}: expected string, got {type(value).__name__}")
    if value == "":
        if allow_empty:
            return ""
        raise NativeDepsError(f"{label}: must not be empty")
    if "\\" in value:
        raise NativeDepsError(f"{label} = {value!r}: backslashes are forbidden; use `/`")
    if value.startswith("/"):
        raise NativeDepsError(f"{label} = {value!r}: leading `/` (absolute path) is forbidden")
    if len(value) >= 2 and value[1] == ":" and value[0].isascii() and value[0].isalpha():
        raise NativeDepsError(f"{label} = {value!r}: Windows drive prefix is forbidden")
    if any(ord(c) < 32 or c in ("\u2028", "\u2029") for c in value):
        raise NativeDepsError(f"{label} = {value!r}: control characters are forbidden")
    parts = value.split("/")
    if any(p == ".." for p in parts):
        raise NativeDepsError(f"{label} = {value!r}: `..` path traversal is forbidden")
    clean_parts = [p for p in parts if p and p != "."]
    if not clean_parts:
        raise NativeDepsError(f"{label} = {value!r}: path must contain at least one normal component")
    return "/".join(clean_parts)


def is_strictly_under(child_rel: str, parent_rel: str) -> bool:
    """Return True when normalized relative path `child_rel` lies strictly inside `parent_rel`."""
    return child_rel.startswith(f"{parent_rel}/")


def _is_permissive_license_expr(lic: str) -> bool:
    if lic in PERMISSIVE_LICENSES:
        return True
    tokens = [
        tok.strip()
        for and_part in lic.split(" AND ")
        for tok in and_part.split(" OR ")
    ]
    return len(tokens) > 1 and all(tok in PERMISSIVE_LICENSES for tok in tokens)


def validate_license_and_linkage(pkg_id: str, lic: str, linkage: str, *, optional: bool = False) -> None:
    """Enforce ADR 0003 / ADR 0005 license allow-list and dynamic-only LGPL rule."""
    if not isinstance(linkage, str) or linkage not in VALID_LINKAGES:
        raise NativeDepsError(
            f"package {pkg_id!r}: invalid linkage {linkage!r}; expected one of {sorted(VALID_LINKAGES)}"
        )
    if not isinstance(lic, str) or not lic.strip():
        raise NativeDepsError(f"package {pkg_id!r}: missing license")

    if lic in RESTRICTED_FIXTURE_LICENSES:
        if not optional or linkage != "header-only":
            raise NativeDepsError(
                f"package {pkg_id!r}: restricted test-data license {lic!r} requires `optional = true` "
                "and linkage = 'header-only'"
            )
        return

    upper = lic.upper()
    if lic in LGPL_LICENSES:
        if linkage != "dynamic-lgpl":
            raise NativeDepsError(
                f"package {pkg_id!r}: LGPL license {lic!r} requires linkage = 'dynamic-lgpl' "
                f"(got {linkage!r}); static or non-dynamic LGPL is forbidden"
            )
        return

    if "GPL" in upper:
        raise NativeDepsError(
            f"package {pkg_id!r}: GPL / non-allowlisted copyleft license {lic!r} is forbidden"
        )

    if _is_permissive_license_expr(lic):
        if linkage == "dynamic-lgpl":
            raise NativeDepsError(
                f"package {pkg_id!r}: permissive license {lic!r} must not use linkage = 'dynamic-lgpl'"
            )
        return

    raise NativeDepsError(
        f"package {pkg_id!r}: license {lic!r} is not on the allow-list "
        f"(permissive: {sorted(PERMISSIVE_LICENSES)}; dynamic-lgpl: {sorted(LGPL_LICENSES)})"
    )


def validate_url(pkg_id: str, url: str, *, allow_local_urls: bool = False) -> None:
    if not isinstance(url, str) or not url.strip():
        raise NativeDepsError(f"package {pkg_id!r}: url must be a non-empty string")
    parsed = urlparse(url)
    if parsed.scheme == "https" and parsed.netloc:
        return
    if allow_local_urls and parsed.scheme == "file":
        return
    if allow_local_urls and parsed.scheme == "http" and parsed.hostname in ("127.0.0.1", "localhost"):
        return
    raise NativeDepsError(f"package {pkg_id!r}: url {url!r} must use https://")


def load_native_config(root: Path) -> tuple[str, str, dict[str, str], str]:
    """Load and validate native_* keys from `<root>/forge.toml` or `<root>/broadsword.toml`."""
    forge_cfg = root / "forge.toml"
    bs_cfg = root / "broadsword.toml"
    if forge_cfg.is_file():
        cfg_path = forge_cfg
        cfg_name = "forge.toml"
    elif bs_cfg.is_file():
        cfg_path = bs_cfg
        cfg_name = "broadsword.toml"
    else:
        raise NativeDepsError(f"missing {forge_cfg} or {bs_cfg}")
    with cfg_path.open("rb") as f:
        data = tomllib.load(f)

    native_dir = validate_relative_path(f"{cfg_name}:native_dir", data.get("native_dir", ""))
    native_manifest = validate_relative_path(
        f"{cfg_name}:native_manifest",
        data.get("native_manifest", "native/manifest.toml" if cfg_name == "forge.toml" else ""),
    )

    pkg_dirs: dict[str, str] = {}
    for key in BROADSWORD_NATIVE_DIR_KEYS:
        if key not in data:
            if key in OPTIONAL_NATIVE_DIR_KEYS:
                pkg_dirs[key] = ""
                continue
            raise NativeDepsError(f"{cfg_name}: missing required key `{key}`")
        val = validate_relative_path(f"{cfg_name}:{key}", data[key], allow_empty=True)
        if val and not is_strictly_under(val, native_dir):
            raise NativeDepsError(
                f"{cfg_name}:{key} = {val!r} must reside under native_dir ({native_dir!r})"
            )
        pkg_dirs[key] = val

    return native_dir, native_manifest, pkg_dirs, cfg_name


def load_broadsword_native_config(root: Path) -> tuple[str, str, dict[str, str]]:
    """Load and validate native_* keys from `<root>/forge.toml` or `<root>/broadsword.toml`."""
    native_dir, native_manifest, pkg_dirs, _ = load_native_config(root)
    return native_dir, native_manifest, pkg_dirs


def _require_str_list(pkg_id: str, field: str, raw: object) -> tuple[str, ...]:
    if not isinstance(raw, list) or not raw:
        raise NativeDepsError(f"package {pkg_id!r}: `{field}` must be a non-empty list of strings")
    out: list[str] = []
    for idx, item in enumerate(raw):
        out.append(validate_relative_path(f"package {pkg_id!r}:{field}[{idx}]", item))
    return tuple(out)


def _optional_path_filter(pkg_id: str, entry: dict) -> tuple[str, ...]:
    present = [k for k in ("include_paths", "extract_paths", "include_globs") if k in entry]
    if len(present) > 1:
        raise NativeDepsError(
            f"package {pkg_id!r}: specify at most one of include_paths, extract_paths, include_globs"
        )
    if not present:
        return ()
    key = present[0]
    return _require_str_list(pkg_id, key, entry[key])


def _optional_exclude_filter(pkg_id: str, entry: dict) -> tuple[str, ...]:
    present = [k for k in ("exclude_paths", "exclude_globs") if k in entry]
    if len(present) > 1:
        raise NativeDepsError(
            f"package {pkg_id!r}: specify at most one of exclude_paths, exclude_globs"
        )
    if not present:
        return ()
    key = present[0]
    return _require_str_list(pkg_id, key, entry[key])


def _optional_health_checks(pkg_id: str, entry: dict) -> tuple[tuple[str, ...], ...]:
    if "health_checks" not in entry:
        return ()
    raw = entry["health_checks"]
    if not isinstance(raw, list):
        raise NativeDepsError(f"package {pkg_id!r}: `health_checks` must be a list of command lists")
    if not raw:
        return ()
    checks: list[tuple[str, ...]] = []
    for idx, cmd in enumerate(raw):
        if not isinstance(cmd, list) or not cmd or not all(isinstance(arg, str) and arg for arg in cmd):
            raise NativeDepsError(f"package {pkg_id!r}: health_checks[{idx}] must be a non-empty list of strings")
        exe_rel = validate_relative_path(f"package {pkg_id!r}:health_checks[{idx}][0]", cmd[0])
        checks.append((exe_rel, *cmd[1:]))
    return tuple(checks)


def _optional_info_paths(pkg_id: str, entry: dict) -> tuple[str, ...]:
    if "info_paths" not in entry:
        return ()
    return _require_str_list(pkg_id, "info_paths", entry["info_paths"])


def _parse_component(
    pkg_id: str,
    idx: int,
    raw_comp: object,
    *,
    allow_local_urls: bool,
) -> ComponentSpec:
    label = f"{pkg_id}.components[{idx}]"
    if not isinstance(raw_comp, dict):
        raise NativeDepsError(f"{label} must be a table")
    comp_id = raw_comp.get("id")
    if not isinstance(comp_id, str) or not _PKG_ID_RE.match(comp_id):
        raise NativeDepsError(f"{label}.id {comp_id!r} is invalid")
    qualified = f"{pkg_id}/{comp_id}"
    version = raw_comp.get("version")
    if not isinstance(version, str) or not version.strip():
        raise NativeDepsError(f"component {qualified!r}: `version` must be a non-empty string")
    lic = raw_comp.get("license", "")
    linkage = raw_comp.get("linkage", "")
    validate_license_and_linkage(qualified, lic, linkage)
    url = raw_comp.get("url", "")
    validate_url(qualified, url, allow_local_urls=allow_local_urls)
    sha256 = raw_comp.get("sha256", "")
    if not isinstance(sha256, str) or not _HEX64_RE.match(sha256):
        raise NativeDepsError(f"component {qualified!r}: `sha256` must be 64 hex characters (got {sha256!r})")
    strip_prefix = validate_relative_path(
        f"component {qualified!r}:strip_prefix", raw_comp.get("strip_prefix", ""), allow_empty=True
    )
    include_paths = _optional_path_filter(qualified, raw_comp)
    exclude_paths = _optional_exclude_filter(qualified, raw_comp)
    info_paths = _optional_info_paths(qualified, raw_comp)
    return ComponentSpec(
        id=comp_id,
        version=version,
        license=lic,
        linkage=linkage,
        url=url,
        sha256=sha256.lower(),
        strip_prefix=strip_prefix,
        include_paths=include_paths,
        exclude_paths=exclude_paths,
        info_paths=info_paths,
    )


def _parse_source_item(
    pkg_id: str,
    idx: int,
    raw_src: object,
    default_license: str,
    default_linkage: str,
    *,
    allow_local_urls: bool,
) -> SourceSpec:
    label = f"{pkg_id}.sources[{idx}]"
    if not isinstance(raw_src, dict):
        raise NativeDepsError(f"{label} must be a table")
    src_id = raw_src.get("id")
    if not isinstance(src_id, str) or not _PKG_ID_RE.match(src_id):
        raise NativeDepsError(f"{label}.id {src_id!r} is invalid")
    qualified = f"{pkg_id}/{src_id}"
    version = raw_src.get("version")
    if not isinstance(version, str) or not version.strip():
        raise NativeDepsError(f"source {qualified!r}: `version` must be a non-empty string")
    lic = raw_src.get("license", default_license)
    linkage = raw_src.get("linkage", default_linkage)
    validate_license_and_linkage(qualified, lic, linkage)
    if "source_url" in raw_src and "url" in raw_src:
        raise NativeDepsError(f"source {qualified!r}: specify `url` or `source_url`, not both")
    url = raw_src.get("source_url", raw_src.get("url", ""))
    validate_url(qualified, url, allow_local_urls=allow_local_urls)
    sha256 = raw_src.get("sha256", "")
    if not isinstance(sha256, str) or not _HEX64_RE.match(sha256):
        raise NativeDepsError(f"source {qualified!r}: `sha256` must be 64 hex characters (got {sha256!r})")
    return SourceSpec(
        id=src_id,
        version=version,
        license=lic,
        linkage=linkage,
        url=url,
        sha256=sha256.lower(),
    )


def _bundle_sha256(items: Sequence[ComponentSpec | SourceSpec]) -> str:
    payload = json.dumps(
        [{"id": c.id, "version": c.version, "sha256": c.sha256} for c in items],
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def _parse_target_spec(
    *,
    pkg_id: str,
    rel_dir: str,
    broadsword_key: str,
    optional: bool,
    base_entry: dict,
    target_entry: dict,
    resolved_platform: str,
    allow_local_urls: bool,
) -> PackageSpec:
    qualified = f"{pkg_id}[{resolved_platform}]"
    version = target_entry.get("version", base_entry.get("version"))
    if not isinstance(version, str) or not version.strip():
        raise NativeDepsError(f"package {qualified!r}: `version` must be a non-empty string")

    lic = target_entry.get("license", base_entry.get("license", ""))
    linkage = target_entry.get("linkage", base_entry.get("linkage", ""))
    validate_license_and_linkage(qualified, lic, linkage, optional=optional)

    kind = target_entry.get("kind", "archive")
    if not isinstance(kind, str) or kind not in VALID_KINDS:
        raise NativeDepsError(
            f"package {qualified!r}: invalid kind {kind!r}; expected one of {sorted(VALID_KINDS)}"
        )

    raw_lic_files = target_entry.get("license_files", base_entry.get("license_files"))
    raw_req_paths = target_entry.get("required_paths", base_entry.get("required_paths"))
    license_files = _require_str_list(qualified, "license_files", raw_lic_files)
    required_paths = _require_str_list(qualified, "required_paths", raw_req_paths)

    if "health_checks" in target_entry:
        health_checks = _optional_health_checks(qualified, target_entry)
    elif target_entry is base_entry:
        health_checks = _optional_health_checks(qualified, base_entry)
    else:
        health_checks = ()

    if kind == "source-build":
        if "components" in target_entry:
            raise NativeDepsError(
                f"package {qualified!r}: source-build target must not set `components`"
            )
        build_script = validate_relative_path(
            f"package {qualified!r}:build_script", target_entry.get("build_script", "")
        )
        install_prefix = validate_relative_path(
            f"package {qualified!r}:install_prefix", target_entry.get("install_prefix", "")
        )
        raw_sources = target_entry.get("sources")
        if raw_sources is not None:
            if "url" in target_entry or "source_url" in target_entry or "sha256" in target_entry:
                raise NativeDepsError(
                    f"package {qualified!r}: source-build with `sources` must not set top-level `url`/`source_url`/`sha256`"
                )
            if not isinstance(raw_sources, list) or not raw_sources:
                raise NativeDepsError(f"package {qualified!r}: `sources` must be a non-empty array of tables")
            srcs: list[SourceSpec] = []
            src_ids: set[str] = set()
            for s_idx, raw_s in enumerate(raw_sources):
                src = _parse_source_item(
                    qualified, s_idx, raw_s, lic, linkage, allow_local_urls=allow_local_urls
                )
                if src.id in src_ids:
                    raise NativeDepsError(f"package {qualified!r}: duplicate source id {src.id!r}")
                if src.linkage == "dynamic-lgpl" and linkage != "dynamic-lgpl":
                    raise NativeDepsError(
                        f"package {qualified!r}: package linkage is {linkage!r} but source {src.id!r} "
                        f"requires 'dynamic-lgpl'"
                    )
                src_ids.add(src.id)
                srcs.append(src)
            sources = tuple(srcs)
            url = ""
            sha256 = _bundle_sha256(sources)
        else:
            if "source_url" in target_entry and "url" in target_entry:
                raise NativeDepsError(
                    f"package {qualified!r}: specify `source_url` or `url`, not both"
                )
            url = target_entry.get("source_url", target_entry.get("url", ""))
            validate_url(qualified, url, allow_local_urls=allow_local_urls)
            sha256 = target_entry.get("sha256", "")
            if not isinstance(sha256, str) or not _HEX64_RE.match(sha256):
                raise NativeDepsError(
                    f"package {qualified!r}: `sha256` must be 64 hex characters (got {sha256!r})"
                )
            sha256 = sha256.lower()
            sources = ()
        include_paths = _optional_path_filter(qualified, target_entry)
        exclude_paths = _optional_exclude_filter(qualified, target_entry)
        return PackageSpec(
            id=pkg_id,
            version=version,
            license=lic,
            linkage=linkage,
            url=url,
            sha256=sha256,
            rel_dir=rel_dir,
            strip_prefix="",
            broadsword_key=broadsword_key,
            license_files=license_files,
            required_paths=required_paths,
            include_paths=include_paths,
            exclude_paths=exclude_paths,
            info_paths=(),
            health_checks=health_checks,
            components=(),
            optional=optional,
            platform=resolved_platform,
            kind="source-build",
            build_script=build_script,
            install_prefix=install_prefix,
            sources=sources,
        )

    # kind == "archive"
    if "build_script" in target_entry or "install_prefix" in target_entry or "sources" in target_entry:
        raise NativeDepsError(
            f"package {qualified!r}: archive target must not set `build_script`, `install_prefix`, or `sources`"
        )
    raw_components = target_entry.get("components")
    if raw_components is not None:
        if "url" in target_entry or "sha256" in target_entry:
            raise NativeDepsError(
                f"package {qualified!r}: bundle with `components` must not set top-level `url` or `sha256`"
            )
        if not isinstance(raw_components, list) or not raw_components:
            raise NativeDepsError(f"package {qualified!r}: `components` must be a non-empty array of tables")
        comps: list[ComponentSpec] = []
        comp_ids: set[str] = set()
        for c_idx, raw_c in enumerate(raw_components):
            comp = _parse_component(qualified, c_idx, raw_c, allow_local_urls=allow_local_urls)
            if comp.id in comp_ids:
                raise NativeDepsError(f"package {qualified!r}: duplicate component id {comp.id!r}")
            if comp.linkage == "dynamic-lgpl" and linkage != "dynamic-lgpl":
                raise NativeDepsError(
                    f"package {qualified!r}: bundle linkage is {linkage!r} but component {comp.id!r} "
                    f"requires 'dynamic-lgpl'"
                )
            comp_ids.add(comp.id)
            comps.append(comp)
        components = tuple(comps)
        url = ""
        sha256 = _bundle_sha256(components)
        strip_prefix = ""
        include_paths: tuple[str, ...] = ()
        exclude_paths = _optional_exclude_filter(qualified, target_entry)
        info_paths: tuple[str, ...] = ()
    else:
        url = target_entry.get("url", "")
        validate_url(qualified, url, allow_local_urls=allow_local_urls)
        sha256 = target_entry.get("sha256", "")
        if not isinstance(sha256, str) or not _HEX64_RE.match(sha256):
            raise NativeDepsError(f"package {qualified!r}: `sha256` must be 64 hex characters (got {sha256!r})")
        sha256 = sha256.lower()
        strip_prefix = validate_relative_path(
            f"package {qualified!r}:strip_prefix", target_entry.get("strip_prefix", ""), allow_empty=True
        )
        include_paths = _optional_path_filter(qualified, target_entry)
        exclude_paths = _optional_exclude_filter(qualified, target_entry)
        info_paths = _optional_info_paths(qualified, target_entry)
        components = ()

    return PackageSpec(
        id=pkg_id,
        version=version,
        license=lic,
        linkage=linkage,
        url=url,
        sha256=sha256,
        rel_dir=rel_dir,
        strip_prefix=strip_prefix,
        broadsword_key=broadsword_key,
        license_files=license_files,
        required_paths=required_paths,
        include_paths=include_paths,
        exclude_paths=exclude_paths,
        info_paths=info_paths,
        health_checks=health_checks,
        components=components,
        optional=optional,
        platform=resolved_platform,
        kind="archive",
    )


def verify_manifest(
    root: Path | None = None,
    manifest_rel: str | None = None,
    *,
    allow_local_urls: bool = False,
    target_platform: str | None = None,
) -> ManifestData:
    """Validate `forge.toml` / `broadsword.toml` native keys and `native/manifest.toml` schema + policy."""
    base = (root or repo_root()).resolve()
    selected_platform = (
        validate_platform("target_platform", target_platform)
        if target_platform is not None
        else host_platform()
    )
    native_dir, cfg_manifest, cfg_pkg_dirs, cfg_name = load_native_config(base)
    mf_rel = validate_relative_path("manifest", manifest_rel) if manifest_rel else cfg_manifest
    mf_path = base / mf_rel
    if not mf_path.is_file():
        raise NativeDepsError(f"manifest file not found: {mf_path}")

    with mf_path.open("rb") as f:
        raw = tomllib.load(f)

    if raw.get("schema_version") != 1:
        raise NativeDepsError(f"{mf_rel}: schema_version must be 1 (got {raw.get('schema_version')!r})")

    raw_pkgs = raw.get("packages")
    if not isinstance(raw_pkgs, list) or not raw_pkgs:
        raise NativeDepsError(f"{mf_rel}: `packages` must be a non-empty array of tables")

    bridges_rel = f"{native_dir}/{BRIDGES_SUBDIR}"
    seen_ids: set[str] = set()
    seen_dirs: set[str] = set()
    packages: list[PackageSpec] = []

    for idx, entry in enumerate(raw_pkgs):
        if not isinstance(entry, dict):
            raise NativeDepsError(f"{mf_rel}: packages[{idx}] must be a table")
        pkg_id = entry.get("id")
        if not isinstance(pkg_id, str) or not _PKG_ID_RE.match(pkg_id):
            raise NativeDepsError(f"{mf_rel}: packages[{idx}].id {pkg_id!r} is invalid")
        if pkg_id in seen_ids:
            raise NativeDepsError(f"{mf_rel}: duplicate package id {pkg_id!r}")
        seen_ids.add(pkg_id)

        rel_dir = validate_relative_path(f"package {pkg_id!r}:rel_dir", entry.get("rel_dir", ""))
        if not is_strictly_under(rel_dir, native_dir):
            raise NativeDepsError(
                f"package {pkg_id!r}: rel_dir {rel_dir!r} must be strictly inside native_dir {native_dir!r}"
            )
        if rel_dir == bridges_rel or is_strictly_under(rel_dir, bridges_rel):
            raise NativeDepsError(
                f"package {pkg_id!r}: rel_dir {rel_dir!r} must not collide with reserved bridges layer {bridges_rel!r}"
            )
        if rel_dir in seen_dirs:
            raise NativeDepsError(f"package {pkg_id!r}: duplicate rel_dir {rel_dir!r}")
        seen_dirs.add(rel_dir)

        broadsword_key = entry.get("broadsword_key", "")
        if broadsword_key:
            if broadsword_key not in cfg_pkg_dirs:
                raise NativeDepsError(
                    f"package {pkg_id!r}: unknown broadsword_key {broadsword_key!r}; "
                    f"expected one of {list(BROADSWORD_NATIVE_DIR_KEYS)}"
                )
            if cfg_pkg_dirs[broadsword_key] and cfg_pkg_dirs[broadsword_key] != rel_dir:
                raise NativeDepsError(
                    f"package {pkg_id!r}: {cfg_name} `{broadsword_key}` ({cfg_pkg_dirs[broadsword_key]!r}) "
                    f"does not match manifest rel_dir ({rel_dir!r})"
                )

        optional = entry.get("optional", False)
        if not isinstance(optional, bool):
            raise NativeDepsError(f"package {pkg_id!r}: `optional` must be a boolean")

        raw_targets = entry.get("targets")
        if raw_targets is not None:
            if not isinstance(raw_targets, dict) or not raw_targets:
                raise NativeDepsError(f"package {pkg_id!r}: `targets` must be a non-empty table")
            has_top_source = any(
                k in entry for k in ("url", "source_url", "components", "sources", "build_script")
            )
            parsed_targets: dict[str, PackageSpec] = {}
            for plat_key, target_tbl in raw_targets.items():
                plat_name = validate_platform(f"package {pkg_id!r}:targets", plat_key)
                if not isinstance(target_tbl, dict):
                    raise NativeDepsError(f"package {pkg_id!r}: targets.{plat_name} must be a table")
                parsed_targets[plat_name] = _parse_target_spec(
                    pkg_id=pkg_id,
                    rel_dir=rel_dir,
                    broadsword_key=broadsword_key,
                    optional=optional,
                    base_entry=entry,
                    target_entry=target_tbl,
                    resolved_platform=plat_name,
                    allow_local_urls=allow_local_urls,
                )
            if has_top_source:
                if "windows-x86_64" in parsed_targets:
                    raise NativeDepsError(
                        f"package {pkg_id!r}: specifies both top-level source fields and targets.windows-x86_64"
                    )
                parsed_targets["windows-x86_64"] = _parse_target_spec(
                    pkg_id=pkg_id,
                    rel_dir=rel_dir,
                    broadsword_key=broadsword_key,
                    optional=optional,
                    base_entry=entry,
                    target_entry=entry,
                    resolved_platform="windows-x86_64",
                    allow_local_urls=allow_local_urls,
                )

            if selected_platform in parsed_targets:
                pkg = parsed_targets[selected_platform]
            elif "any" in parsed_targets:
                pkg = parsed_targets["any"]
            else:
                raise NativeDepsError(
                    f"package {pkg_id!r}: no target defined for platform {selected_platform!r} "
                    f"(available: {sorted(parsed_targets)})"
                )
        else:
            if "platform" in entry:
                declared_plat = validate_platform(f"package {pkg_id!r}:platform", entry["platform"])
                if declared_plat != "any" and declared_plat != selected_platform:
                    if optional:
                        # Still check the entry, so a bad one fails on every platform.
                        _parse_target_spec(
                            pkg_id=pkg_id,
                            rel_dir=rel_dir,
                            broadsword_key=broadsword_key,
                            optional=optional,
                            base_entry=entry,
                            target_entry=entry,
                            resolved_platform=declared_plat,
                            allow_local_urls=allow_local_urls,
                        )
                        continue
                    raise NativeDepsError(
                        f"package {pkg_id!r}: target platform {declared_plat!r} does not match "
                        f"host platform {selected_platform!r}"
                    )
                resolved_plat = declared_plat
            else:
                resolved_plat = selected_platform
            pkg = _parse_target_spec(
                pkg_id=pkg_id,
                rel_dir=rel_dir,
                broadsword_key=broadsword_key,
                optional=optional,
                base_entry=entry,
                target_entry=entry,
                resolved_platform=resolved_plat,
                allow_local_urls=allow_local_urls,
            )

        packages.append(pkg)

    return ManifestData(
        root=base,
        native_dir=native_dir,
        native_manifest=mf_rel,
        config_native_dirs=cfg_pkg_dirs,
        packages=tuple(packages),
        platform=selected_platform,
    )


def _strip_archive_member(
    member_name: str,
    strip_prefix: str,
    *,
    allow_skip_prefix: bool = False,
) -> str | None:
    """Validate an archive member path and strip `strip_prefix` if configured."""
    norm = member_name.replace("\\", "/")
    if norm.endswith("/"):
        norm = norm.rstrip("/")
    if not norm:
        return None
    if norm.startswith("/"):
        raise NativeDepsError(f"archive member {member_name!r}: absolute path is forbidden")
    if len(norm) >= 2 and norm[1] == ":" and norm[0].isascii() and norm[0].isalpha():
        raise NativeDepsError(f"archive member {member_name!r}: drive prefix is forbidden")
    parts = norm.split("/")
    if any(p == ".." for p in parts):
        raise NativeDepsError(f"archive member {member_name!r}: `..` path traversal is forbidden")
    clean = "/".join(p for p in parts if p and p != ".")
    if not clean:
        return None
    if strip_prefix:
        if clean == strip_prefix:
            return None
        if clean.startswith(f"{strip_prefix}/"):
            clean = clean[len(strip_prefix) + 1 :]
        elif allow_skip_prefix:
            return None
        else:
            raise NativeDepsError(
                f"archive member {member_name!r} does not start with expected strip_prefix {strip_prefix!r}"
            )
    return validate_relative_path(f"archive member {member_name!r}", clean)


def _validate_in_tree_symlink(label: str, rel: str, link_target: str) -> str:
    """Allow relative symlinks that resolve strictly inside the staged root; reject escaping/absolute links."""
    if not isinstance(link_target, str) or not link_target:
        raise NativeDepsError(f"{label} ({rel!r}): empty symlink target is forbidden")
    if "\\" in link_target:
        raise NativeDepsError(f"{label} ({rel!r} -> {link_target!r}): backslashes in symlink target are forbidden")
    if link_target.startswith("/"):
        raise NativeDepsError(f"{label} ({rel!r} -> {link_target!r}): absolute symlink target is forbidden")
    if len(link_target) >= 2 and link_target[1] == ":" and link_target[0].isascii() and link_target[0].isalpha():
        raise NativeDepsError(f"{label} ({rel!r} -> {link_target!r}): drive-prefixed symlink target is forbidden")
    if any(ord(c) < 32 or c in ("\u2028", "\u2029") for c in link_target):
        raise NativeDepsError(f"{label} ({rel!r} -> {link_target!r}): control characters in symlink target are forbidden")

    stack = rel.split("/")[:-1]
    for part in link_target.split("/"):
        if not part or part == ".":
            continue
        if part == "..":
            if not stack:
                raise NativeDepsError(
                    f"{label} ({rel!r} -> {link_target!r}): symlink escapes staged tree"
                )
            stack.pop()
        else:
            stack.append(part)
    if not stack:
        raise NativeDepsError(
            f"{label} ({rel!r} -> {link_target!r}): symlink resolves to staged root"
        )
    return "/".join(stack)


def _assert_no_symlink_ancestors(root_dir: Path, rel: str) -> None:
    """Reject writing or creating paths through an intermediate symlink directory."""
    cur = root_dir
    for part in rel.split("/")[:-1]:
        cur = cur / part
        if cur.is_symlink() or cur.is_junction():
            raise NativeDepsError(f"path {rel!r} traverses symlink ancestor {part!r}")


def _verify_symlink_chains(root_dir: Path, symlinks: dict[str, str]) -> None:
    """Verify every symlink stays inside `root_dir`, has no cycles, and resolves within `root_dir`."""
    root_resolved = root_dir.resolve()
    resolved_targets: dict[str, str] = {}
    for rel, raw_target in symlinks.items():
        resolved_targets[rel] = _validate_in_tree_symlink("staged symlink", rel, raw_target)

    for rel in symlinks:
        cur = rel
        seen: set[str] = {cur}
        hops = 0
        while cur in resolved_targets:
            nxt = resolved_targets[cur]
            hops += 1
            if hops > _MAX_SYMLINK_HOPS or nxt in seen:
                raise NativeDepsError(f"staged symlink cycle or excessive depth at {rel!r}")
            seen.add(nxt)
            cur = nxt
        final = (root_dir / rel).resolve()
        if not final.is_relative_to(root_resolved) or final == root_resolved:
            raise NativeDepsError(f"staged symlink {rel!r} resolves outside staged tree")


def _apply_unix_mode(path: Path, mode_bits: int) -> None:
    """Preserve Unix permission bits (including execute bits) while stripping setuid/setgid/sticky."""
    if os.name == "nt":
        return
    perm = mode_bits & 0o777
    if perm:
        os.chmod(path, perm | 0o400)


def _file_mode_str(path: Path) -> str:
    return f"{stat.S_IMODE(path.lstat().st_mode) & 0o777:04o}"


def _create_in_tree_symlink(dest_dir: Path, rel: str, link_target: str) -> None:
    _validate_in_tree_symlink("archive symlink", rel, link_target)
    _assert_no_symlink_ancestors(dest_dir, rel)
    link_path = dest_dir / rel
    link_path.parent.mkdir(parents=True, exist_ok=True)
    if link_path.is_symlink() or link_path.exists():
        link_path.unlink()
    try:
        os.symlink(link_target, link_path)
    except OSError as exc:
        raise NativeDepsError(
            f"failed to create relative symlink {rel!r} -> {link_target!r}: {exc}"
        ) from exc


def _matches_patterns(rel_path: str, patterns: tuple[str, ...]) -> bool:
    if not patterns:
        return True
    return any(fnmatch.fnmatchcase(rel_path, pat) for pat in patterns)


def _matches_exclude(rel_path: str, exclude_paths: tuple[str, ...]) -> bool:
    if not exclude_paths:
        return False
    for pat in exclude_paths:
        if fnmatch.fnmatchcase(rel_path, pat):
            return True
        # Treat exact dir prefix (`busybox`) or glob (`busybox/*`) uniformly for directory entries too.
        trimmed = pat.rstrip("/")
        if trimmed.endswith("/*"):
            prefix = trimmed[:-2]
            if rel_path == prefix or rel_path.startswith(f"{prefix}/"):
                return True
        elif "/" not in trimmed and "*" not in trimmed and "?" not in trimmed:
            if rel_path == trimmed or rel_path.startswith(f"{trimmed}/"):
                return True
    return False


def _should_extract(
    rel_path: str,
    include_paths: tuple[str, ...],
    exclude_paths: tuple[str, ...],
) -> bool:
    return _matches_patterns(rel_path, include_paths) and not _matches_exclude(rel_path, exclude_paths)


def _find_tar_bin() -> str:
    if os.name == "nt":
        win_tar = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" / "tar.exe"
        if win_tar.is_file():
            return str(win_tar)
    tar_bin = shutil.which("tar")
    if not tar_bin:
        raise NativeDepsError("archive extraction requires `tar` (bsdtar on Windows or tar --zstd on Unix)")
    return tar_bin


def _tar_version_text(tar_bin: str) -> str:
    res = subprocess.run(
        [tar_bin, "--version"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    return ((res.stdout or "") + "\n" + (res.stderr or "")).lower()


def _tar_supports_zstd(tar_bin: str) -> bool:
    ver_lower = _tar_version_text(tar_bin)
    if "libzstd" in ver_lower:
        return True
    if "gnu tar" in ver_lower:
        return _find_zstd_bin() is not None
    return "zstd" in ver_lower


def _find_zstd_bin() -> str | None:
    found = shutil.which("zstd")
    if found:
        return found
    if os.name == "nt":
        for cand in (
            Path(r"C:\ProgramData\chocolatey\bin\zstd.exe"),
            Path(r"C:\Program Files\Git\usr\bin\zstd.exe"),
            Path(r"C:\Program Files\zstd\zstd.exe"),
        ):
            if cand.is_file():
                return str(cand)
    return None


def _find_7z_bin() -> str | None:
    for name in ("7zz", "7z", "7za"):
        found = shutil.which(name)
        if found:
            return found
    return None


def _extract_zip(
    archive: Path,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
) -> None:
    matched_any = False
    created_symlinks: dict[str, str] = {}
    dest_resolved = dest_dir.resolve()
    try:
        with zipfile.ZipFile(archive, "r") as zf:
            for info in zf.infolist():
                unix_mode = (info.external_attr >> 16) & 0o177777
                ftype = stat.S_IFMT(unix_mode)
                if ftype in (stat.S_IFIFO, stat.S_IFCHR, stat.S_IFBLK, stat.S_IFSOCK):
                    raise NativeDepsError(f"archive special member {info.filename!r} is forbidden")
                if ftype == stat.S_IFLNK:
                    rel = _strip_archive_member(info.filename, strip_prefix, allow_skip_prefix=bool(include_paths))
                    try:
                        link_target = zf.read(info).decode("utf-8")
                    except UnicodeDecodeError as exc:
                        raise NativeDepsError(f"archive symlink {info.filename!r} has non-UTF-8 target") from exc
                    if not rel:
                        _validate_in_tree_symlink("archive symlink", info.filename, link_target)
                        continue
                    _validate_in_tree_symlink("archive symlink", rel, link_target)
                    if not _should_extract(rel, include_paths, exclude_paths):
                        continue
                    matched_any = True
                    _create_in_tree_symlink(dest_dir, rel, link_target)
                    created_symlinks[rel] = link_target
                    continue
                if info.is_dir():
                    rel = _strip_archive_member(info.filename, strip_prefix, allow_skip_prefix=bool(include_paths))
                    if rel and not include_paths and not _matches_exclude(rel, exclude_paths):
                        _assert_no_symlink_ancestors(dest_dir, rel)
                        (dest_dir / rel).mkdir(parents=True, exist_ok=True)
                    continue
                rel = _strip_archive_member(info.filename, strip_prefix, allow_skip_prefix=bool(include_paths))
                if not rel:
                    continue
                if not _should_extract(rel, include_paths, exclude_paths):
                    continue
                matched_any = True
                _assert_no_symlink_ancestors(dest_dir, rel)
                target = (dest_dir / rel).resolve()
                if not target.is_relative_to(dest_resolved):
                    raise NativeDepsError(f"archive member {info.filename!r} escapes destination")
                target.parent.mkdir(parents=True, exist_ok=True)
                with zf.open(info, "r") as src, target.open("wb") as dst:
                    shutil.copyfileobj(src, dst, length=1024 * 1024)
                if ftype == stat.S_IFREG or (unix_mode & 0o111):
                    _apply_unix_mode(target, unix_mode)
    except NativeDepsError:
        raise
    except (zipfile.BadZipFile, zlib.error, lzma.LZMAError, EOFError, RuntimeError, OSError) as exc:
        raise NativeDepsError(f"corrupt or unreadable zip archive {archive.name!r}: {exc}") from exc

    if created_symlinks:
        _verify_symlink_chains(dest_dir, created_symlinks)
    if include_paths and not matched_any:
        raise NativeDepsError(f"archive {archive.name!r}: no members matched include_paths {list(include_paths)}")


def _extract_tar_stream(
    tf: tarfile.TarFile,
    archive_name: str,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
) -> None:
    matched_any = False
    created_symlinks: dict[str, str] = {}
    dest_resolved = dest_dir.resolve()
    for member in tf:
        if member.islnk() or member.ischr() or member.isblk() or member.isfifo() or member.isdev():
            raise NativeDepsError(f"archive special/hardlink member {member.name!r} is forbidden")
        rel = _strip_archive_member(member.name, strip_prefix, allow_skip_prefix=bool(include_paths))
        if member.issym():
            check_rel = rel or member.name
            _validate_in_tree_symlink("archive symlink", check_rel, member.linkname)
            if not rel or not _should_extract(rel, include_paths, exclude_paths):
                continue
            matched_any = True
            _create_in_tree_symlink(dest_dir, rel, member.linkname)
            created_symlinks[rel] = member.linkname
            continue
        if not rel:
            continue
        if not _should_extract(rel, include_paths, exclude_paths):
            continue
        _assert_no_symlink_ancestors(dest_dir, rel)
        target = (dest_dir / rel).resolve()
        if not target.is_relative_to(dest_resolved):
            raise NativeDepsError(f"archive member {member.name!r} escapes destination")
        if member.isdir():
            if not include_paths:
                target.mkdir(parents=True, exist_ok=True)
        elif member.isfile():
            matched_any = True
            target.parent.mkdir(parents=True, exist_ok=True)
            src = tf.extractfile(member)
            if src is None:
                raise NativeDepsError(f"unable to read archive member {member.name!r}")
            with src, target.open("wb") as dst:
                shutil.copyfileobj(src, dst, length=1024 * 1024)
            _apply_unix_mode(target, member.mode)
    if created_symlinks:
        _verify_symlink_chains(dest_dir, created_symlinks)
    if include_paths and not matched_any:
        raise NativeDepsError(f"archive {archive_name!r}: no members matched include_paths {list(include_paths)}")


def _extract_tar(
    archive: Path,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
) -> None:
    try:
        with tarfile.open(archive, "r:*") as tf:
            _extract_tar_stream(tf, archive.name, dest_dir, strip_prefix, include_paths, exclude_paths)
    except NativeDepsError:
        raise
    except (tarfile.TarError, EOFError, zlib.error, lzma.LZMAError, OSError) as exc:
        raise NativeDepsError(f"corrupt or unreadable tar archive {archive.name!r}: {exc}") from exc


def _extract_tar_zst_stdlib(
    archive: Path,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
) -> None:
    assert _stdlib_zstd is not None
    try:
        with _stdlib_zstd.open(archive, "rb") as zstream:
            with tarfile.open(fileobj=zstream, mode="r|") as tf:
                _extract_tar_stream(tf, archive.name, dest_dir, strip_prefix, include_paths, exclude_paths)
            # Drain any remaining bytes so trailing zstd frame truncation/checksum corruption fails closed.
            while zstream.read(65536):
                pass
    except NativeDepsError:
        raise
    except (tarfile.TarError, EOFError, OSError, getattr(_stdlib_zstd, "ZstdError", Exception)) as exc:
        raise NativeDepsError(f"corrupt or unreadable tar.zst archive {archive.name!r}: {exc}") from exc


def _stage_extracted_tree(
    src_root: Path,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
    *,
    skip_names: tuple[str, ...] = (),
    copy_files: bool = False,
    allow_symlinks: bool = True,
    fmt_label: str = "archive",
    source_name: str = "",
) -> None:
    """Validate and move/copy files and safe in-tree relative symlinks from `src_root` into `dest_dir`."""
    dest_resolved = dest_dir.resolve()
    matched_entries = 0
    created_symlinks: dict[str, str] = {}

    def _on_walk_err(error: OSError) -> None:
        raise error

    for root_dir, dirnames, filenames in os.walk(src_root, followlinks=False, onerror=_on_walk_err):
        root_path = Path(root_dir)
        kept_dirs: list[str] = []
        for dname in dirnames:
            dpath = root_path / dname
            rel_raw = dpath.relative_to(src_root).as_posix()
            if dpath.is_junction():
                raise NativeDepsError(f"extracted junction {rel_raw!r} is forbidden")
            if dpath.is_symlink():
                if not allow_symlinks:
                    raise NativeDepsError(f"{fmt_label} archive symlink {rel_raw!r} is forbidden")
                link_target = os.readlink(dpath)
                rel = _strip_archive_member(rel_raw, strip_prefix, allow_skip_prefix=bool(include_paths))
                _validate_in_tree_symlink("extracted symlink", rel or rel_raw, link_target)
                if rel and _should_extract(rel, include_paths, exclude_paths):
                    _create_in_tree_symlink(dest_dir, rel, link_target)
                    created_symlinks[rel] = link_target
                    matched_entries += 1
                continue
            kept_dirs.append(dname)
            rel = _strip_archive_member(rel_raw, strip_prefix, allow_skip_prefix=bool(include_paths))
            if rel and not include_paths and not _matches_exclude(rel, exclude_paths):
                _assert_no_symlink_ancestors(dest_dir, rel)
                (dest_dir / rel).mkdir(parents=True, exist_ok=True)
        dirnames[:] = kept_dirs

        for fname in filenames:
            src = root_path / fname
            rel_raw = src.relative_to(src_root).as_posix()
            if rel_raw in skip_names:
                continue
            if src.is_junction():
                raise NativeDepsError(f"extracted junction {rel_raw!r} is forbidden")
            if src.is_symlink():
                if not allow_symlinks:
                    raise NativeDepsError(f"{fmt_label} archive symlink {rel_raw!r} is forbidden")
                link_target = os.readlink(src)
                rel = _strip_archive_member(rel_raw, strip_prefix, allow_skip_prefix=bool(include_paths))
                _validate_in_tree_symlink("extracted symlink", rel or rel_raw, link_target)
                if not rel or not _should_extract(rel, include_paths, exclude_paths):
                    continue
                _create_in_tree_symlink(dest_dir, rel, link_target)
                created_symlinks[rel] = link_target
                matched_entries += 1
                continue
            if not src.is_file():
                raise NativeDepsError(f"extracted special file {rel_raw!r} is forbidden")
            rel = _strip_archive_member(rel_raw, strip_prefix, allow_skip_prefix=bool(include_paths))
            if not rel or not _should_extract(rel, include_paths, exclude_paths):
                continue
            _assert_no_symlink_ancestors(dest_dir, rel)
            target = (dest_dir / rel).resolve()
            if not target.is_relative_to(dest_resolved):
                raise NativeDepsError(f"{fmt_label} member {rel_raw!r} escapes destination")
            target.parent.mkdir(parents=True, exist_ok=True)
            mode_bits = stat.S_IMODE(src.lstat().st_mode)
            if copy_files:
                shutil.copy2(src, target)
            else:
                os.replace(src, target)
            _apply_unix_mode(target, mode_bits)
            matched_entries += 1

    if created_symlinks:
        _verify_symlink_chains(dest_dir, created_symlinks)
    if include_paths and matched_entries == 0:
        raise NativeDepsError(
            f"{fmt_label} {source_name!r}: no files matched include_paths {list(include_paths)}"
        )


def _inspect_and_extract_cli_tar(
    archive: Path,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
    *,
    zstd: bool = False,
    fmt_label: str = "tar",
) -> None:
    tar_bin = _find_tar_bin()
    if zstd and not _tar_supports_zstd(tar_bin):
        zstd_bin = _find_zstd_bin()
        if not zstd_bin:
            raise NativeDepsError(
                f"{tar_bin} does not support zstd and no `zstd` executable was found on PATH"
            )
        with tempfile.TemporaryDirectory(prefix=".zstd-dec-", dir=str(dest_dir.parent)) as tmp_str:
            dec_tar = Path(tmp_str) / "payload.tar"
            dec = subprocess.run(
                [zstd_bin, "-d", "-f", "-q", "-o", str(dec_tar), str(archive)],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                check=False,
            )
            if dec.returncode != 0 or not dec_tar.is_file():
                raise NativeDepsError(
                    f"failed to decompress {fmt_label} archive {archive.name}: {dec.stderr.strip()}"
                )
            _extract_tar(dec_tar, dest_dir, strip_prefix, include_paths, exclude_paths)
        return

    zstd_flags = ["--zstd"] if zstd else []

    verbose = subprocess.run(
        [tar_bin, *zstd_flags, "-tvf", str(archive)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if verbose.returncode != 0:
        raise NativeDepsError(
            f"failed to inspect {fmt_label} archive {archive.name}: {verbose.stderr.strip()}"
        )
    for line in verbose.stdout.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        mode_tok = stripped.split(None, 1)[0]
        if mode_tok and mode_tok[0] in ("h", "c", "b", "p"):
            raise NativeDepsError(
                f"{fmt_label} archive special/hardlink member is forbidden: {stripped}"
            )
        if mode_tok and mode_tok[0] == "l":
            if " -> " not in stripped:
                raise NativeDepsError(f"{fmt_label} archive malformed symlink listing: {stripped}")
            left, link_target = stripped.rsplit(" -> ", 1)
            link_name = left.split()[-1]
            rel = _strip_archive_member(link_name, strip_prefix, allow_skip_prefix=bool(include_paths))
            _validate_in_tree_symlink(f"{fmt_label} archive symlink", rel or link_name, link_target)

    listing = subprocess.run(
        [tar_bin, *zstd_flags, "-tf", str(archive)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if listing.returncode != 0:
        raise NativeDepsError(
            f"failed to list {fmt_label} archive {archive.name}: {listing.stderr.strip()}"
        )

    selected_raw: list[str] = []
    for raw_line in listing.stdout.splitlines():
        name = raw_line.strip()
        if not name:
            continue
        rel = _strip_archive_member(name, strip_prefix, allow_skip_prefix=bool(include_paths))
        if not rel or name.endswith("/"):
            continue
        if _should_extract(rel, include_paths, exclude_paths):
            selected_raw.append(name)

    if include_paths and not selected_raw:
        raise NativeDepsError(
            f"{fmt_label} archive {archive.name!r}: no members matched include_paths {list(include_paths)}"
        )

    with tempfile.TemporaryDirectory(prefix=".tar-ext-", dir=str(dest_dir.parent)) as tmp_str:
        tmp_ext = Path(tmp_str)
        res = subprocess.run(
            [tar_bin, *zstd_flags, "-xf", str(archive), "-C", str(tmp_ext)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        if res.returncode != 0:
            raise NativeDepsError(
                f"failed to extract {fmt_label} archive {archive.name}: {res.stderr.strip()}"
            )
        _stage_extracted_tree(
            tmp_ext,
            dest_dir,
            strip_prefix,
            include_paths,
            exclude_paths,
            fmt_label=fmt_label,
            source_name=archive.name,
        )


def _parse_7z_slt_entries(stdout: str) -> list[dict[str, str]]:
    """Parse `7z l -slt` technical listing into per-member key/value dicts."""
    entries: list[dict[str, str]] = []
    in_body = False
    current: dict[str, str] = {}
    for raw_line in stdout.splitlines():
        line = raw_line.rstrip("\r\n")
        if not in_body:
            if line.startswith("----------"):
                in_body = True
            continue
        if not line.strip():
            if current:
                entries.append(current)
                current = {}
            continue
        if " = " in line:
            k, v = line.split(" = ", 1)
            current[k.strip()] = v
        elif line.endswith(" ="):
            current[line[:-2].strip()] = ""
    if current:
        entries.append(current)
    return entries


def _is_7z_slt_symlink(item: dict[str, str]) -> bool:
    """Detect symlink members in `7z l -slt` output via `Symbolic Link`, `Attributes`, or `Mode`."""
    if item.get("Symbolic Link", ""):
        return True
    for field in ("Attributes", "Mode"):
        raw = item.get(field, "").strip()
        if not raw:
            continue
        for tok in raw.split():
            # Unix mode string like `lrwxrwxrwx` or `l---------`
            if len(tok) == 10 and tok[0] == "l" and all(c in "rwxstST-" for c in tok[1:]):
                return True
            # 7-Zip attribute flags containing `L` (symlink / reparse point), e.g. `L_`, `DL_`, `....L`
            if tok.endswith("_") and "L" in tok[:-1]:
                return True
            if len(tok) <= 6 and all(c in "DRHSACILN." for c in tok) and "L" in tok:
                return True
    return False


def _extract_7z(
    archive: Path,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
) -> None:
    seven_zip = _find_7z_bin()
    if seven_zip:
        listing = subprocess.run(
            [seven_zip, "l", "-slt", str(archive)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        if listing.returncode != 0:
            detail = (listing.stderr or listing.stdout or "").strip()
            raise NativeDepsError(f"failed to inspect 7z archive {archive.name!r}: {detail}")
        entries = _parse_7z_slt_entries(listing.stdout)
        for item in entries:
            raw_path = item.get("Path", "")
            if not raw_path:
                continue
            _strip_archive_member(raw_path, strip_prefix, allow_skip_prefix=bool(include_paths))
            if _is_7z_slt_symlink(item):
                raise NativeDepsError(f"7z archive symlink {raw_path!r} is forbidden")
        with tempfile.TemporaryDirectory(prefix=".7z-ext-", dir=str(dest_dir.parent)) as tmp_str:
            tmp_ext = Path(tmp_str)
            res = subprocess.run(
                [seven_zip, "x", "-y", f"-o{tmp_ext}", str(archive)],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                check=False,
            )
            if res.returncode != 0:
                detail = (res.stderr or res.stdout or "").strip()
                raise NativeDepsError(f"failed to extract 7z archive {archive.name!r}: {detail}")
            _stage_extracted_tree(
                tmp_ext,
                dest_dir,
                strip_prefix,
                include_paths,
                exclude_paths,
                allow_symlinks=False,
                fmt_label="7z",
                source_name=archive.name,
            )
        return

    if importlib.util.find_spec("py7zr") is not None:
        import py7zr  # type: ignore[import-not-found]

        try:
            with py7zr.SevenZipFile(archive, mode="r") as szf:
                for finfo in szf.list():
                    _strip_archive_member(finfo.filename, strip_prefix, allow_skip_prefix=bool(include_paths))
                    st_mode = getattr(finfo, "st_mode", None)
                    if getattr(finfo, "is_symlink", False) or (
                        isinstance(st_mode, int) and stat.S_IFMT(st_mode) == stat.S_IFLNK
                    ):
                        raise NativeDepsError(f"7z archive symlink {finfo.filename!r} is forbidden")
                with tempfile.TemporaryDirectory(prefix=".7z-ext-", dir=str(dest_dir.parent)) as tmp_str:
                    tmp_ext = Path(tmp_str)
                    szf.extractall(path=tmp_ext)
                    _stage_extracted_tree(
                        tmp_ext,
                        dest_dir,
                        strip_prefix,
                        include_paths,
                        exclude_paths,
                        allow_symlinks=False,
                        fmt_label="7z",
                        source_name=archive.name,
                    )
        except NativeDepsError:
            raise
        except Exception as exc:
            raise NativeDepsError(f"corrupt or unreadable 7z archive {archive.name!r}: {exc}") from exc
        return

    if os.name == "nt":
        tar_bin = _find_tar_bin()
        if "bsdtar" in _tar_version_text(tar_bin):
            _inspect_and_extract_cli_tar(
                archive, dest_dir, strip_prefix, include_paths, exclude_paths, zstd=False, fmt_label="7z"
            )
            return

    raise NativeDepsError(
        f"cannot extract .7z archive {archive.name!r}: no 7z extractor found "
        "(requires 7z/7za/7zz CLI on PATH or Python package `py7zr`)"
    )


def _stage_conda_info_licenses(
    info_tar_zst: Path,
    dest_dir: Path,
    info_paths: tuple[str, ...],
    comp_id: str,
) -> None:
    """Extract explicitly requested `info_paths` from a `.conda` `info-*.tar.zst` into `licenses/<comp_id>/`."""
    with tempfile.TemporaryDirectory(prefix=".conda-info-", dir=str(dest_dir.parent)) as tmp_str:
        tmp_info = Path(tmp_str)
        if _stdlib_zstd is not None:
            _extract_tar_zst_stdlib(info_tar_zst, tmp_info, "", include_paths=info_paths)
        else:
            _inspect_and_extract_cli_tar(
                info_tar_zst,
                tmp_info,
                "",
                include_paths=info_paths,
                zstd=True,
                fmt_label="conda-info",
            )
        lic_root = (dest_dir / "licenses" / comp_id).resolve()
        staged_count = 0
        for root_dir, _, files in os.walk(tmp_info):
            for fname in files:
                src = Path(root_dir) / fname
                rel = src.relative_to(tmp_info).as_posix()
                if rel.startswith("info/licenses/"):
                    sub = rel[len("info/licenses/") :]
                elif rel.startswith("info/"):
                    sub = rel[len("info/") :]
                else:
                    sub = rel
                sub = validate_relative_path(f"conda info license {rel!r}", sub)
                target = (lic_root / sub).resolve()
                if not target.is_relative_to(lic_root):
                    raise NativeDepsError(f"conda info member {rel!r} escapes license directory")
                target.parent.mkdir(parents=True, exist_ok=True)
                os.replace(src, target)
                staged_count += 1
        if staged_count == 0:
            raise NativeDepsError(
                f"conda info archive {info_tar_zst.name!r}: no files matched info_paths {list(info_paths)}"
            )


def _extract_conda(
    archive: Path,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
    info_paths: tuple[str, ...] = (),
    comp_id: str = "pkg",
) -> None:
    try:
        zf = zipfile.ZipFile(archive, "r")
    except (zipfile.BadZipFile, OSError) as exc:
        raise NativeDepsError(f"corrupt or unreadable conda archive {archive.name!r}: {exc}") from exc
    with zf:
        pkg_members: list[str] = []
        info_members: list[str] = []
        for info in zf.infolist():
            mode = (info.external_attr >> 16) & 0o170000
            if mode == 0o120000:
                raise NativeDepsError(f"conda archive symlink {info.filename!r} is forbidden")
            rel = _strip_archive_member(info.filename, "")
            if not rel:
                continue
            if rel.startswith("pkg-") and rel.endswith(".tar.zst"):
                pkg_members.append(info.filename)
            elif rel.startswith("info-") and rel.endswith(".tar.zst"):
                info_members.append(info.filename)

        if not pkg_members:
            raise NativeDepsError(f"conda archive {archive.name!r}: missing pkg-*.tar.zst payload")
        if info_paths and not info_members:
            raise NativeDepsError(f"conda archive {archive.name!r}: info_paths requested but info-*.tar.zst missing")

        with tempfile.TemporaryDirectory(prefix=".conda-work-", dir=str(dest_dir.parent)) as tmp_str:
            tmp_dir = Path(tmp_str)
            for member_name in pkg_members:
                inner_path = tmp_dir / Path(member_name).name
                try:
                    with zf.open(member_name, "r") as src, inner_path.open("wb") as dst:
                        shutil.copyfileobj(src, dst, length=1024 * 1024)
                except (zipfile.BadZipFile, zlib.error, EOFError, RuntimeError, OSError) as exc:
                    raise NativeDepsError(
                        f"corrupt conda payload {member_name!r} in {archive.name!r}: {exc}"
                    ) from exc
                if _stdlib_zstd is not None:
                    _extract_tar_zst_stdlib(
                        inner_path, dest_dir, strip_prefix, include_paths, exclude_paths
                    )
                else:
                    _inspect_and_extract_cli_tar(
                        inner_path,
                        dest_dir,
                        strip_prefix,
                        include_paths=include_paths,
                        exclude_paths=exclude_paths,
                        zstd=True,
                        fmt_label="conda-pkg",
                    )
            if info_paths:
                for member_name in info_members:
                    inner_path = tmp_dir / Path(member_name).name
                    try:
                        with zf.open(member_name, "r") as src, inner_path.open("wb") as dst:
                            shutil.copyfileobj(src, dst, length=1024 * 1024)
                    except (zipfile.BadZipFile, zlib.error, EOFError, RuntimeError, OSError) as exc:
                        raise NativeDepsError(
                            f"corrupt conda info payload {member_name!r} in {archive.name!r}: {exc}"
                        ) from exc
                    _stage_conda_info_licenses(inner_path, dest_dir, info_paths, comp_id)


def extract_archive(
    archive: Path,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
    *,
    info_paths: tuple[str, ...] = (),
    comp_id: str = "pkg",
) -> None:
    name = archive.name.lower()
    if name.endswith(".zip"):
        _extract_zip(archive, dest_dir, strip_prefix, include_paths, exclude_paths)
    elif name.endswith((".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.bz2", ".tbz2", ".tar")):
        _extract_tar(archive, dest_dir, strip_prefix, include_paths, exclude_paths)
    elif name.endswith((".tar.zst", ".tzst")):
        if _stdlib_zstd is not None:
            _extract_tar_zst_stdlib(archive, dest_dir, strip_prefix, include_paths, exclude_paths)
        else:
            _inspect_and_extract_cli_tar(
                archive, dest_dir, strip_prefix, include_paths, exclude_paths, zstd=True, fmt_label="tar.zst"
            )
    elif name.endswith(".conda"):
        _extract_conda(archive, dest_dir, strip_prefix, include_paths, exclude_paths, info_paths, comp_id)
    elif name.endswith(".7z"):
        _extract_7z(archive, dest_dir, strip_prefix, include_paths, exclude_paths)
    else:
        raise NativeDepsError(f"unsupported archive format for {archive.name!r}")


def _archive_suffix(url: str) -> str:
    path_name = Path(urlparse(url).path).name.lower()
    for ext in (".pkg.tar.zst", ".tar.zst", ".tar.gz", ".tar.xz", ".tar.bz2", ".conda", ".zip", ".7z", ".tgz", ".txz", ".tbz2", ".tzst", ".tar"):
        if path_name.endswith(ext):
            return ext
    return Path(path_name).suffix or ".bin"


def _download_and_verify(url: str, expected_sha256: str, scratch_dir: Path) -> Path:
    """Download `url` into `scratch_dir`, verify SHA-256, and return path to temp archive."""
    scratch_dir.mkdir(parents=True, exist_ok=True)
    suffix = _archive_suffix(url)
    fd, tmp_name = tempfile.mkstemp(prefix="native-dl-", suffix=suffix, dir=str(scratch_dir))
    os.close(fd)
    tmp_path = Path(tmp_name)
    max_attempts = 3
    try:
        for attempt in range(1, max_attempts + 1):
            hasher = hashlib.sha256()
            try:
                req = Request(url, headers={"User-Agent": "Broadsword-native-deps/1.0"})
                with urlopen(req, timeout=180) as resp, tmp_path.open("wb") as out:
                    while True:
                        chunk = resp.read(1024 * 1024)
                        if not chunk:
                            break
                        hasher.update(chunk)
                        out.write(chunk)
                actual = hasher.hexdigest().lower()
                if actual != expected_sha256.lower():
                    raise NativeDepsError(
                        f"SHA-256 mismatch for {url}: expected {expected_sha256.lower()}, got {actual}"
                    )
                return tmp_path
            except HTTPError as err:
                if err.code in (429, 500, 502, 503, 504) and attempt < max_attempts:
                    time.sleep(attempt)
                    continue
                raise NativeDepsError(f"failed to download {url}: HTTP {err.code} {err.reason}") from err
            except (URLError, TimeoutError, OSError) as err:
                if attempt < max_attempts:
                    time.sleep(attempt)
                    continue
                raise NativeDepsError(f"failed to download {url}: {err}") from err
        raise NativeDepsError(f"failed to download {url} after {max_attempts} attempts")
    except Exception:
        tmp_path.unlink(missing_ok=True)
        raise


def _parse_receipt_mode(pkg_id: str, rel: str, raw_mode: object) -> str:
    """Parse a build-receipt mode value (`"0755"`, `"755"`, or int) masked to `& 0o777`."""
    if isinstance(raw_mode, str) and re.fullmatch(r"^[0-7]{3,4}$", raw_mode):
        mode_val = int(raw_mode, 8) & 0o777
        return f"{mode_val:04o}"
    if isinstance(raw_mode, int) and not isinstance(raw_mode, bool) and 0 <= raw_mode <= 0o7777:
        return f"{raw_mode & 0o777:04o}"
    raise NativeDepsError(
        f"package {pkg_id!r}: {BUILD_RECEIPT_NAME} entry {rel!r} has invalid mode {raw_mode!r}"
    )


def _verify_source_build_receipt(
    install_dir: Path, pkg: PackageSpec
) -> tuple[dict[str, str], dict[str, str], dict[str, str]]:
    """Validate `build-receipt.json` inside a local source-build install prefix and return expected files/modes/symlinks."""
    receipt_path = install_dir / BUILD_RECEIPT_NAME
    if receipt_path.is_symlink() or not receipt_path.is_file():
        raise NativeDepsError(
            f"package {pkg.id!r}: missing {BUILD_RECEIPT_NAME} in {install_dir}; run `{pkg.build_script}` first"
        )
    try:
        raw = json.loads(receipt_path.read_text(encoding="utf-8"), object_pairs_hook=_unique_fields)
    except (OSError, ValueError, RecursionError) as exc:
        raise NativeDepsError(
            f"package {pkg.id!r}: unreadable or malformed {BUILD_RECEIPT_NAME} in {install_dir}"
        ) from exc
    if not isinstance(raw, dict):
        raise NativeDepsError(f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} must be a JSON object")

    rec_platform = raw.get("platform")
    if rec_platform is not None and rec_platform != pkg.platform:
        raise NativeDepsError(
            f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} platform mismatch "
            f"(got {rec_platform!r}, expected {pkg.platform!r})"
        )
    rec_pkg = raw.get("package", raw.get("id"))
    if rec_pkg is not None and rec_pkg != pkg.id:
        raise NativeDepsError(
            f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} package mismatch (got {rec_pkg!r})"
        )

    # Collect (url, sha256) pairs recorded by the build script (supports both single and multi-source shapes).
    recorded_pairs: list[tuple[str, str]] = []
    top_url = raw.get("source_url", raw.get("url"))
    top_sha = raw.get("sha256", raw.get("source_sha256"))
    if isinstance(top_url, str) and isinstance(top_sha, str):
        recorded_pairs.append((top_url, top_sha.lower()))
    raw_sources = raw.get("sources")
    if isinstance(raw_sources, list):
        for item in raw_sources:
            if isinstance(item, dict):
                s_url = item.get("source_url", item.get("url"))
                s_sha = item.get("sha256", item.get("source_sha256"))
                if isinstance(s_url, str) and isinstance(s_sha, str):
                    recorded_pairs.append((s_url, s_sha.lower()))

    expected_pairs = (
        [(s.url, s.sha256.lower()) for s in pkg.sources]
        if pkg.sources
        else [(pkg.url, pkg.sha256.lower())]
    )
    for exp_url, exp_sha in expected_pairs:
        if (exp_url, exp_sha) not in recorded_pairs:
            raise NativeDepsError(
                f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} source/SHA-256 mismatch for {exp_url} "
                f"(expected {exp_sha})"
            )

    raw_files = raw.get("files")
    if not isinstance(raw_files, list) or not raw_files:
        raise NativeDepsError(
            f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} must contain a non-empty `files` list"
        )
    if "file_count" in raw:
        fcount = raw["file_count"]
        if not isinstance(fcount, int) or isinstance(fcount, bool) or fcount != len(raw_files):
            raise NativeDepsError(
                f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} file_count ({fcount!r}) does not match files length ({len(raw_files)})"
            )

    expected_hashes: dict[str, str] = {}
    expected_modes: dict[str, str] = {}
    expected_symlinks: dict[str, str] = {}
    for entry in raw_files:
        if not isinstance(entry, dict):
            raise NativeDepsError(
                f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} `files` entries must be JSON objects"
            )
        rel = validate_relative_path(f"{BUILD_RECEIPT_NAME} file entry", entry.get("path"))
        if rel in (BUILD_RECEIPT_NAME, RECEIPT_NAME):
            raise NativeDepsError(
                f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} must not list receipt file {rel!r}"
            )
        if rel in expected_hashes or rel in expected_symlinks:
            raise NativeDepsError(
                f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} contains duplicate path {rel!r}"
            )
        kind = entry.get("kind")
        if kind == "file":
            sha = entry.get("sha256")
            if not isinstance(sha, str) or not _HEX64_RE.fullmatch(sha):
                raise NativeDepsError(
                    f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} file {rel!r} has invalid sha256 {sha!r}"
                )
            expected_hashes[rel] = sha.lower()
            expected_modes[rel] = _parse_receipt_mode(pkg.id, rel, entry.get("mode"))
        elif kind == "symlink":
            target = entry.get("target")
            if not isinstance(target, str):
                raise NativeDepsError(
                    f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} symlink {rel!r} missing string `target`"
                )
            _validate_in_tree_symlink(f"{BUILD_RECEIPT_NAME} symlink", rel, target)
            expected_symlinks[rel] = target
        else:
            raise NativeDepsError(
                f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} entry {rel!r} has invalid kind {kind!r}"
            )
    if not expected_hashes:
        raise NativeDepsError(
            f"package {pkg.id!r}: {BUILD_RECEIPT_NAME} `files` list must include at least one regular file"
        )
    return expected_hashes, expected_modes, expected_symlinks


def _stage_from_source_build(
    pkg: PackageSpec, staging_dir: Path
) -> tuple[dict[str, str], dict[str, str], dict[str, str]]:
    """Verify and stage a locally built SDK from `${BROADSWORD_SDK_PREFIX}/<install_prefix>`."""
    prefix_root = sdk_prefix_root().resolve()
    raw_install = prefix_root / pkg.install_prefix
    if raw_install.is_symlink() or raw_install.is_junction():
        raise NativeDepsError(f"package {pkg.id!r}: install prefix {raw_install} must not be a symlink")
    install_dir = raw_install.resolve()
    if not install_dir.is_relative_to(prefix_root) or install_dir == prefix_root:
        raise NativeDepsError(f"package {pkg.id!r}: install prefix {pkg.install_prefix!r} escapes {prefix_root}")
    if not install_dir.is_dir():
        raise NativeDepsError(
            f"package {pkg.id!r}: source-build install prefix not found at {install_dir}; "
            f"run `{pkg.build_script}` first"
        )
    expected_hashes, expected_modes, expected_symlinks = _verify_source_build_receipt(install_dir, pkg)
    # Verify the entire install prefix matches `build-receipt.json` files[] before copying.
    _scan_tree_integrity(
        install_dir,
        expected_hashes,
        expected_modes,
        expected_symlinks,
        receipt_name=BUILD_RECEIPT_NAME,
    )
    _stage_extracted_tree(
        install_dir,
        staging_dir,
        "",
        pkg.include_paths,
        pkg.exclude_paths,
        skip_names=(BUILD_RECEIPT_NAME,),
        copy_files=True,
        fmt_label="source-build",
        source_name=pkg.install_prefix,
    )
    staged_hashes = {
        rel: sha
        for rel, sha in expected_hashes.items()
        if _should_extract(rel, pkg.include_paths, pkg.exclude_paths)
    }
    staged_modes = {
        rel: mode
        for rel, mode in expected_modes.items()
        if _should_extract(rel, pkg.include_paths, pkg.exclude_paths)
    }
    staged_symlinks = {
        rel: tgt
        for rel, tgt in expected_symlinks.items()
        if _should_extract(rel, pkg.include_paths, pkg.exclude_paths)
    }
    return staged_hashes, staged_modes, staged_symlinks


_GPL_FORBIDDEN_SENTINELS = (
    "busybox/LICENSE.txt",
    "busybox/bin/busybox.exe",
    "share/make/COPYING.txt",
    "share/gendef/COPYING.txt",
    "bin/mingw32-make.exe",
    "bin/gendef.exe",
)


def verify_staged_tree(pkg_dir: Path, pkg: PackageSpec) -> list[str]:
    """Return list of missing/empty required paths, license files, or forbidden excluded/GPL files."""
    missing: list[str] = []
    if not pkg_dir.is_dir():
        return ["<dir missing>"]
    pkg_resolved = pkg_dir.resolve()
    for rel in (*pkg.license_files, *pkg.required_paths):
        p = pkg_dir / rel
        if p.is_symlink():
            try:
                _validate_in_tree_symlink("staged symlink", rel, os.readlink(p))
            except NativeDepsError as exc:
                missing.append(str(exc))
                continue
        if not p.is_file() or not p.resolve().is_relative_to(pkg_resolved) or p.stat().st_size == 0:
            missing.append(rel)
    for sentinel in _GPL_FORBIDDEN_SENTINELS:
        if (pkg_dir / sentinel).exists():
            missing.append(f"forbidden GPL path present: {sentinel}")
    if pkg.exclude_paths:
        for root_dir, dirnames, filenames in os.walk(pkg_dir, followlinks=False):
            rel_dir = Path(root_dir).relative_to(pkg_dir)
            if rel_dir != Path("."):
                rel_dir_posix = rel_dir.as_posix()
                if _matches_exclude(rel_dir_posix, pkg.exclude_paths):
                    missing.append(f"forbidden excluded dir present: {rel_dir_posix}")
                    dirnames[:] = []
                    continue
            for fname in filenames:
                rel_file = (rel_dir / fname).as_posix() if rel_dir != Path(".") else fname
                if _matches_exclude(rel_file, pkg.exclude_paths):
                    missing.append(f"forbidden excluded path present: {rel_file}")
    return missing


def _receipt_components(pkg: PackageSpec) -> list[dict[str, str]]:
    return [
        {
            "id": c.id,
            "version": c.version,
            "license": c.license,
            "linkage": c.linkage,
            "sha256": c.sha256,
            "url": c.url,
        }
        for c in pkg.components
    ]


def _receipt_sources(pkg: PackageSpec) -> list[dict[str, str]]:
    return [
        {
            "id": s.id,
            "version": s.version,
            "license": s.license,
            "linkage": s.linkage,
            "sha256": s.sha256,
            "url": s.url,
        }
        for s in pkg.sources
    ]


def _build_receipt(pkg: PackageSpec) -> dict[str, object]:
    receipt: dict[str, object] = {
        "id": pkg.id,
        "version": pkg.version,
        "license": pkg.license,
        "linkage": pkg.linkage,
        "platform": pkg.platform,
        "sha256": pkg.sha256,
        "rel_dir": pkg.rel_dir,
        "extraction": [
            {
                "strip_prefix": source.strip_prefix,
                "include_paths": list(source.include_paths),
                "exclude_paths": list(source.exclude_paths),
                "info_paths": list(source.info_paths),
            }
            for source in pkg.components or (pkg,)
        ],
    }
    if pkg.exclude_paths:
        receipt["exclude_paths"] = list(pkg.exclude_paths)
    if pkg.kind == "source-build":
        receipt["kind"] = "source-build"
        receipt["build_script"] = pkg.build_script
        receipt["install_prefix"] = pkg.install_prefix
        if pkg.sources:
            receipt["sources"] = _receipt_sources(pkg)
        else:
            receipt["source_url"] = pkg.url
    elif pkg.components:
        receipt["components"] = _receipt_components(pkg)
    else:
        receipt["url"] = pkg.url
    return receipt


def _unique_fields(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate receipt key")
    return result


def _receipt_spec(
    pkg_dir: Path, pkg: PackageSpec
) -> tuple[dict[str, str], dict[str, str], dict[str, str]]:
    receipt_path = pkg_dir / RECEIPT_NAME
    if pkg_dir.is_symlink() or pkg_dir.is_junction() or receipt_path.is_symlink():
        raise NativeDepsError("invalid package or receipt link")
    if not receipt_path.is_file():
        raise NativeDepsError("missing receipt")
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"), object_pairs_hook=_unique_fields)
    except (OSError, ValueError, RecursionError) as exc:
        raise NativeDepsError("unreadable or malformed receipt") from exc
    if not isinstance(receipt, dict):
        raise NativeDepsError("malformed receipt")
    metadata = _build_receipt(pkg)
    if "files_sha256" not in receipt and "extraction" not in receipt:
        legacy_meta = {k: v for k, v in metadata.items() if k not in ("extraction", "platform", "kind")}
        if receipt == legacy_meta:
            raise NativeDepsError(
                "unverified (legacy receipt lacks extraction recipe, platform, files_mode, and staged file hashes)"
            )
    files = receipt.pop("files_sha256", None)
    modes = receipt.pop("files_mode", None)
    symlinks = receipt.pop("symlinks", None)
    if "platform" not in receipt:
        pre_platform_meta = {k: v for k, v in metadata.items() if k not in ("platform", "kind")}
        if receipt == pre_platform_meta and isinstance(files, dict) and files:
            raise NativeDepsError("unverified (receipt predates platform/files_mode; re-fetch)")
        raise NativeDepsError("stale")
    if receipt.get("platform") != pkg.platform:
        raise NativeDepsError(
            f"wrong platform (receipt={receipt.get('platform')!r}, expected={pkg.platform!r})"
        )
    if receipt != metadata:
        raise NativeDepsError("stale")
    if not isinstance(files, dict) or not files or not all(
        isinstance(k, str) and isinstance(value, str) and _HEX64_RE.fullmatch(value)
        for k, value in files.items()
    ):
        raise NativeDepsError("malformed receipt file hashes")
    if not isinstance(modes, dict) or set(modes.keys()) != set(files.keys()) or not all(
        isinstance(value, str) and _MODE_RE.fullmatch(value) for value in modes.values()
    ):
        raise NativeDepsError("malformed receipt file modes")
    if symlinks is None:
        symlinks = {}
    if not isinstance(symlinks, dict) or not all(
        isinstance(k, str) and isinstance(v, str) for k, v in symlinks.items()
    ):
        raise NativeDepsError("malformed receipt symlinks")
    return files, modes, symlinks


def _receipt_files(pkg_dir: Path, pkg: PackageSpec) -> dict[str, str]:
    files, _, _ = _receipt_spec(pkg_dir, pkg)
    return files


def _staged_entries(
    pkg_dir: Path,
    *,
    receipt_name: str = RECEIPT_NAME,
) -> tuple[dict[str, Path], dict[str, str]]:
    """Enumerate actual regular files and validated in-tree relative symlinks."""
    def fail(error: OSError) -> None:
        raise error

    regular_files: dict[str, Path] = {}
    symlinks: dict[str, str] = {}
    for root, dirs, names in pkg_dir.walk(on_error=fail):
        kept_dirs: list[str] = []
        for dname in dirs:
            dpath = root / dname
            if dpath.is_junction():
                raise NativeDepsError(f"forbidden staged junction: {dpath}")
            if dpath.is_symlink():
                rel = dpath.relative_to(pkg_dir).as_posix()
                link_target = os.readlink(dpath)
                _validate_in_tree_symlink("staged symlink", rel, link_target)
                symlinks[rel] = link_target
            else:
                kept_dirs.append(dname)
        dirs[:] = kept_dirs

        for name in names:
            path = root / name
            if path.is_junction():
                raise NativeDepsError(f"forbidden staged junction: {path}")
            if path.is_symlink():
                if path == pkg_dir / receipt_name:
                    raise NativeDepsError(f"forbidden receipt symlink: {path}")
                rel = path.relative_to(pkg_dir).as_posix()
                link_target = os.readlink(path)
                _validate_in_tree_symlink("staged symlink", rel, link_target)
                symlinks[rel] = link_target
                continue
            if not path.is_file():
                raise NativeDepsError(f"not a regular staged file: {path}")
            if path != pkg_dir / receipt_name:
                regular_files[path.relative_to(pkg_dir).as_posix()] = path

    if symlinks:
        _verify_symlink_chains(pkg_dir, symlinks)
    return regular_files, symlinks


def _staged_files(pkg_dir: Path) -> Iterator[tuple[str, Path]]:
    """Enumerate actual regular files only. Never use receipt keys as filesystem paths."""
    regular_files, _ = _staged_entries(pkg_dir)
    for rel in sorted(regular_files):
        yield rel, regular_files[rel]


def _scan_tree_integrity(
    pkg_dir: Path,
    expected_hashes: dict[str, str] | None = None,
    expected_modes: dict[str, str] | None = None,
    expected_symlinks: dict[str, str] | None = None,
    *,
    receipt_name: str = RECEIPT_NAME,
) -> tuple[dict[str, str], dict[str, str], dict[str, str]]:
    """Hash regular files, record Unix modes, and validate relative symlinks."""
    regular_files, symlinks = _staged_entries(pkg_dir, receipt_name=receipt_name)
    hashes: dict[str, str] = {}
    modes: dict[str, str] = {}
    for rel in sorted(regular_files):
        path = regular_files[rel]
        if expected_hashes is not None and rel not in expected_hashes:
            raise NativeDepsError(f"unexpected staged file: {rel}")
        with path.open("rb") as stream:
            hashes[rel] = hashlib.file_digest(stream, "sha256").hexdigest()
        if expected_hashes is not None and hashes[rel] != expected_hashes[rel]:
            raise NativeDepsError(f"staged SHA-256 mismatch: {rel}")
        mode_str = _file_mode_str(path)
        modes[rel] = mode_str
        if expected_modes is not None and os.name != "nt":
            if rel not in expected_modes or mode_str != expected_modes[rel]:
                raise NativeDepsError(
                    f"staged file mode mismatch: {rel} (got {mode_str}, expected {expected_modes.get(rel)})"
                )
    if expected_hashes is not None and len(hashes) != len(expected_hashes):
        raise NativeDepsError(f"missing staged file: {min(expected_hashes.keys() - hashes.keys())}")
    if expected_symlinks is not None:
        for rel, target in symlinks.items():
            if rel not in expected_symlinks:
                raise NativeDepsError(f"unexpected staged symlink: {rel}")
            if target != expected_symlinks[rel]:
                raise NativeDepsError(
                    f"staged symlink target mismatch: {rel} (got {target!r}, expected {expected_symlinks[rel]!r})"
                )
        if len(symlinks) != len(expected_symlinks):
            raise NativeDepsError(f"missing staged symlink: {min(expected_symlinks.keys() - symlinks.keys())}")
    return hashes, modes, symlinks


def _file_hashes(pkg_dir: Path, expected: dict[str, str] | None = None) -> dict[str, str]:
    """Stamp a verified extraction, or check the entire staged tree against expected hashes."""
    hashes, _, _ = _scan_tree_integrity(pkg_dir, expected_hashes=expected)
    return hashes


def _receipt_state(pkg_dir: Path, pkg: PackageSpec) -> str:
    try:
        expected_hashes, expected_modes, expected_symlinks = _receipt_spec(pkg_dir, pkg)
        _scan_tree_integrity(pkg_dir, expected_hashes, expected_modes, expected_symlinks)
    except NativeDepsError as exc:
        return str(exc)
    except OSError as exc:
        return f"unreadable staged files: {exc}"
    return "staged"


def _receipt_matches(pkg_dir: Path, pkg: PackageSpec) -> bool:
    return _receipt_state(pkg_dir, pkg) == "staged"


def bridge_output_dir(manifest: ManifestData, pkg_id: str) -> Path:
    """Return the separate hashed bridge output directory outside `<root>/<pkg.rel_dir>`."""
    if not any(p.id == pkg_id for p in manifest.packages):
        known = ", ".join(p.id for p in manifest.packages)
        raise NativeDepsError(f"unknown package {pkg_id!r}; known: {known}")
    bridges_root = (manifest.root / manifest.native_dir / BRIDGES_SUBDIR).resolve()
    out_dir = (bridges_root / pkg_id).resolve()
    if not out_dir.is_relative_to(bridges_root) or out_dir == bridges_root:
        raise NativeDepsError(f"bridge output dir for {pkg_id!r} escapes {bridges_root}")
    return out_dir


def _sdk_receipt_sha256(pkg_dir: Path) -> str:
    receipt_path = pkg_dir / RECEIPT_NAME
    if receipt_path.is_symlink() or not receipt_path.is_file():
        raise NativeDepsError(f"missing staged SDK receipt at {receipt_path}")
    with receipt_path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def seal_bridge_layer(
    manifest: ManifestData,
    pkg: PackageSpec,
    artifacts: Sequence[Path | str] = (),
) -> dict[str, object]:
    """Stage/seal compiled C++ bridges in a separate hashed layer outside the staged SDK tree."""
    pkg_dir = manifest.root / pkg.rel_dir
    if not _receipt_matches(pkg_dir, pkg) or verify_staged_tree(pkg_dir, pkg):
        raise NativeDepsError(
            f"package {pkg.id!r}: staged SDK at {pkg.rel_dir!r} must be valid before sealing bridge layer"
        )
    out_dir = bridge_output_dir(manifest, pkg.id)
    out_dir.mkdir(parents=True, exist_ok=True)
    if out_dir.is_symlink() or out_dir.is_junction():
        raise NativeDepsError(f"bridge output dir {out_dir} must not be a symlink")

    for raw_art in artifacts:
        src = Path(raw_art)
        if not src.is_file() or src.is_symlink():
            raise NativeDepsError(f"bridge artifact must be an existing regular file: {src}")
        dst = (out_dir / src.name).resolve()
        if not dst.is_relative_to(out_dir.resolve()):
            raise NativeDepsError(f"bridge artifact {src.name!r} escapes {out_dir}")
        shutil.copy2(src, dst)
        _apply_unix_mode(dst, stat.S_IMODE(src.lstat().st_mode))

    hashes, modes, symlinks = _scan_tree_integrity(out_dir, receipt_name=BRIDGE_RECEIPT_NAME)
    if not hashes:
        raise NativeDepsError(f"package {pkg.id!r}: bridge layer {out_dir} contains no bridge artifacts")

    receipt: dict[str, object] = {
        "sdk_id": pkg.id,
        "sdk_version": pkg.version,
        "sdk_platform": pkg.platform,
        "sdk_sha256": pkg.sha256,
        "sdk_rel_dir": pkg.rel_dir,
        "sdk_receipt_sha256": _sdk_receipt_sha256(pkg_dir),
        "files_sha256": hashes,
        "files_mode": modes,
        "symlinks": symlinks,
    }
    (out_dir / BRIDGE_RECEIPT_NAME).write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
    return receipt


def verify_bridge_layer(manifest: ManifestData, pkg: PackageSpec) -> str:
    """Verify the separate C++ bridge output layer if present (`absent`, `staged`, or failure reason)."""
    out_dir = bridge_output_dir(manifest, pkg.id)
    if out_dir.is_symlink() or out_dir.is_junction() or (out_dir.exists() and not out_dir.is_dir()):
        return "invalid bridge directory"
    if not out_dir.exists():
        return "absent"
    receipt_path = out_dir / BRIDGE_RECEIPT_NAME
    if receipt_path.is_symlink():
        return "invalid bridge receipt link"
    if not receipt_path.is_file():
        return "missing bridge receipt"
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"), object_pairs_hook=_unique_fields)
    except (OSError, ValueError, RecursionError):
        return "unreadable or malformed bridge receipt"
    if not isinstance(receipt, dict):
        return "malformed bridge receipt"

    pkg_dir = manifest.root / pkg.rel_dir
    try:
        current_sdk_receipt_sha = _sdk_receipt_sha256(pkg_dir)
    except NativeDepsError:
        return "stale bridge (SDK missing or unstaged)"

    expected_meta = {
        "sdk_id": pkg.id,
        "sdk_version": pkg.version,
        "sdk_platform": pkg.platform,
        "sdk_sha256": pkg.sha256,
        "sdk_rel_dir": pkg.rel_dir,
        "sdk_receipt_sha256": current_sdk_receipt_sha,
    }
    files = receipt.pop("files_sha256", None)
    modes = receipt.pop("files_mode", None)
    symlinks = receipt.pop("symlinks", None)
    if receipt.get("sdk_platform") != pkg.platform:
        return f"wrong bridge platform (receipt={receipt.get('sdk_platform')!r}, expected={pkg.platform!r})"
    if receipt != expected_meta:
        return "stale bridge"
    if not isinstance(files, dict) or not files or not all(
        isinstance(k, str) and isinstance(v, str) and _HEX64_RE.fullmatch(v) for k, v in files.items()
    ):
        return "malformed bridge file hashes"
    if not isinstance(modes, dict) or set(modes.keys()) != set(files.keys()) or not all(
        isinstance(v, str) and _MODE_RE.fullmatch(v) for v in modes.values()
    ):
        return "malformed bridge file modes"
    if symlinks is None:
        symlinks = {}
    if not isinstance(symlinks, dict) or not all(
        isinstance(k, str) and isinstance(v, str) for k, v in symlinks.items()
    ):
        return "malformed bridge symlinks"
    try:
        _scan_tree_integrity(
            out_dir, files, modes, symlinks, receipt_name=BRIDGE_RECEIPT_NAME
        )
    except NativeDepsError as exc:
        return f"bridge {exc}"
    except OSError as exc:
        return f"unreadable bridge files: {exc}"
    return "staged"


def _cleanup_abandoned_staging(staging_parent: Path, pkg_id: str) -> None:
    for entry in staging_parent.iterdir():
        if entry.is_dir() and entry.name.startswith(f".staging-{pkg_id}-"):
            shutil.rmtree(entry, ignore_errors=True)


def _find_rollback_backups(staging_parent: Path, pkg_id: str) -> list[Path]:
    if not staging_parent.is_dir():
        return []
    return sorted(
        (
            entry
            for entry in staging_parent.iterdir()
            if entry.is_dir() and entry.name.startswith(f".rollback-{pkg_id}-")
        ),
        key=lambda p: p.stat().st_mtime,
        reverse=True,
    )


def recover_interrupted_install(target_dir: Path, pkg_id: str) -> bool:
    """Restore an abandoned `.rollback-<id>-*` backup if `target_dir` was lost mid-swap."""
    staging_parent = target_dir.parent
    if not staging_parent.is_dir():
        return False
    _cleanup_abandoned_staging(staging_parent, pkg_id)
    backups = _find_rollback_backups(staging_parent, pkg_id)
    if target_dir.exists():
        for b in backups:
            shutil.rmtree(b, ignore_errors=True)
        return False
    for b in backups:
        os.replace(b, target_dir)
        for stale in backups[1:]:
            shutil.rmtree(stale, ignore_errors=True)
        return True
    return False


def _run_pkg_health_checks(staging_dir: Path, pkg: PackageSpec) -> None:
    if not pkg.health_checks:
        return
    env = os.environ.copy()
    # LLDB embeds a separate Python interpreter. Keep its imports from writing
    # bytecode into the SDK between the two integrity scans.
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    bin_dir = staging_dir / "bin"
    if bin_dir.is_dir():
        env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
    if os.name != "nt":
        lib_dirs = [str(d) for d in (staging_dir / "lib", staging_dir / "lib64") if d.is_dir()]
        if lib_dirs:
            lib_env_key = "DYLD_LIBRARY_PATH" if sys.platform == "darwin" else "LD_LIBRARY_PATH"
            existing = env.get(lib_env_key, "")
            prefix = os.pathsep.join(lib_dirs)
            env[lib_env_key] = f"{prefix}{os.pathsep}{existing}" if existing else prefix
    staging_resolved = staging_dir.resolve()
    for cmd_tuple in pkg.health_checks:
        cmd_path = staging_resolved / cmd_tuple[0]
        exe_resolved = cmd_path.resolve()
        if not exe_resolved.is_relative_to(staging_resolved) or not exe_resolved.is_file():
            raise NativeDepsError(
                f"package {pkg.id!r}: health check executable missing in staged tree: {cmd_tuple[0]}"
            )
        res = subprocess.run(
            [str(cmd_path), *cmd_tuple[1:]],
            cwd=str(staging_resolved),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=60,
            check=False,
        )
        if res.returncode != 0:
            detail = (res.stderr or res.stdout or "").strip()
            raise NativeDepsError(
                f"package {pkg.id!r}: staged health check `{cmd_tuple[0]}` failed (exit {res.returncode}): {detail}"
            )


def _atomic_swap_with_rollback(
    staging_dir: Path,
    target_dir: Path,
    pkg: PackageSpec,
    *,
    health_check=None,
    expected_files: dict[str, str] | None = None,
    expected_modes: dict[str, str] | None = None,
    expected_symlinks: dict[str, str] | None = None,
) -> None:
    """Validate `staging_dir`, run health checks, and atomically swap over `target_dir` with rollback backup."""
    missing = verify_staged_tree(staging_dir, pkg)
    if missing:
        raise NativeDepsError(
            f"package {pkg.id!r}: staged tree missing required/license files or has forbidden paths: {missing}"
        )
    files, modes, symlinks = _scan_tree_integrity(
        staging_dir, expected_files, expected_modes, expected_symlinks
    )
    _run_pkg_health_checks(staging_dir, pkg)
    if health_check is not None:
        health_check(staging_dir)
    if pkg.health_checks or health_check is not None:
        _scan_tree_integrity(staging_dir, files, modes, symlinks)

    receipt = _build_receipt(pkg)
    receipt["files_sha256"] = files
    receipt["files_mode"] = modes
    receipt["symlinks"] = symlinks
    (staging_dir / RECEIPT_NAME).write_text(
        json.dumps(receipt, indent=2) + "\n", encoding="utf-8"
    )

    backup_dir: Path | None = None
    if target_dir.exists():
        backup_dir = target_dir.parent / f".rollback-{pkg.id}-{os.getpid()}"
        if backup_dir.exists():
            shutil.rmtree(backup_dir)
        os.replace(target_dir, backup_dir)
    try:
        os.replace(staging_dir, target_dir)
    except Exception:
        if backup_dir is not None and backup_dir.exists() and not target_dir.exists():
            try:
                os.replace(backup_dir, target_dir)
            except OSError:
                pass
        raise
    if backup_dir is not None and backup_dir.exists():
        shutil.rmtree(backup_dir, ignore_errors=True)


def fetch_package(
    manifest: ManifestData,
    pkg: PackageSpec,
    *,
    force: bool = False,
    health_check=None,
) -> str:
    """Fetch, verify, and stage `pkg` into `<root>/<pkg.rel_dir>`. Returns status summary."""
    target_dir = manifest.root / pkg.rel_dir
    recover_interrupted_install(target_dir, pkg.id)
    if not force and target_dir.is_dir():
        if _receipt_matches(target_dir, pkg) and not verify_staged_tree(target_dir, pkg):
            return f"{pkg.id}: cached ({pkg.version})"

    scratch_dir = manifest.root / "scratch" / "native-downloads"
    staging_parent = target_dir.parent
    staging_parent.mkdir(parents=True, exist_ok=True)
    staging_dir = Path(
        tempfile.mkdtemp(prefix=f".staging-{pkg.id}-", dir=str(staging_parent))
    )
    try:
        expected_files: dict[str, str] | None = None
        expected_modes: dict[str, str] | None = None
        expected_symlinks: dict[str, str] | None = None
        if pkg.kind == "source-build":
            expected_files, expected_modes, expected_symlinks = _stage_from_source_build(pkg, staging_dir)
        elif pkg.components:
            for comp in pkg.components:
                archive_path = _download_and_verify(comp.url, comp.sha256, scratch_dir)
                try:
                    comp_excludes = tuple(dict.fromkeys([*pkg.exclude_paths, *comp.exclude_paths]))
                    extract_archive(
                        archive_path,
                        staging_dir,
                        comp.strip_prefix,
                        comp.include_paths,
                        comp_excludes,
                        info_paths=comp.info_paths,
                        comp_id=comp.id,
                    )
                finally:
                    archive_path.unlink(missing_ok=True)
        else:
            archive_path = _download_and_verify(pkg.url, pkg.sha256, scratch_dir)
            try:
                extract_archive(
                    archive_path,
                    staging_dir,
                    pkg.strip_prefix,
                    pkg.include_paths,
                    pkg.exclude_paths,
                    info_paths=pkg.info_paths,
                    comp_id=pkg.id,
                )
            finally:
                archive_path.unlink(missing_ok=True)

        _atomic_swap_with_rollback(
            staging_dir,
            target_dir,
            pkg,
            health_check=health_check,
            expected_files=expected_files,
            expected_modes=expected_modes,
            expected_symlinks=expected_symlinks,
        )
        if pkg.kind == "source-build":
            return f"{pkg.id}: staged ({pkg.version}, source-build)"
        if pkg.components:
            return f"{pkg.id}: staged ({pkg.version}, {len(pkg.components)} components)"
        return f"{pkg.id}: staged ({pkg.version})"
    except Exception:
        shutil.rmtree(staging_dir, ignore_errors=True)
        raise


def sanitize_staged_package(
    manifest: ManifestData,
    pkg: PackageSpec,
    *,
    health_check=None,
) -> str:
    """Clean excluded files from an already-staged package inside a temp dir, check health, and atomic-swap."""
    target_dir = manifest.root / pkg.rel_dir
    recover_interrupted_install(target_dir, pkg.id)
    if not target_dir.is_dir():
        raise NativeDepsError(f"package {pkg.id!r}: cannot sanitize missing directory {target_dir}")
    # Cleaning a local tree must never create a new trust baseline for its bytes.
    expected_hashes, expected_modes, expected_symlinks = _receipt_spec(target_dir, pkg)
    if not verify_staged_tree(target_dir, pkg) and _receipt_matches(target_dir, pkg):
        _run_pkg_health_checks(target_dir, pkg)
        return f"{pkg.id}: clean ({pkg.version})"

    staging_parent = target_dir.parent
    staging_dir = Path(
        tempfile.mkdtemp(prefix=f".staging-{pkg.id}-", dir=str(staging_parent))
    )
    removed = 0
    try:
        regular_files, symlinks = _staged_entries(target_dir)
        for rel in sorted(regular_files):
            src = regular_files[rel]
            if _matches_exclude(rel, pkg.exclude_paths) or rel in _GPL_FORBIDDEN_SENTINELS:
                removed += 1
                continue
            if rel not in expected_hashes:
                raise NativeDepsError(f"unexpected staged file: {rel}")
            dst = staging_dir / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)
            _apply_unix_mode(dst, stat.S_IMODE(src.lstat().st_mode))
        for rel, link_target in sorted(symlinks.items()):
            if _matches_exclude(rel, pkg.exclude_paths):
                removed += 1
                continue
            if rel not in expected_symlinks:
                raise NativeDepsError(f"unexpected staged symlink: {rel}")
            _create_in_tree_symlink(staging_dir, rel, link_target)
        _atomic_swap_with_rollback(
            staging_dir,
            target_dir,
            pkg,
            health_check=health_check,
            expected_files=expected_hashes,
            expected_modes=expected_modes,
            expected_symlinks=expected_symlinks,
        )
        return f"{pkg.id}: sanitized ({removed} excluded file(s) removed)"
    except Exception:
        shutil.rmtree(staging_dir, ignore_errors=True)
        raise


def dir_size_mb(path: Path) -> float:
    if not path.exists():
        return 0.0
    total = 0
    for root, _, files in os.walk(path, followlinks=False):
        for name in files:
            p = Path(root) / name
            if p.is_symlink():
                continue
            try:
                total += p.lstat().st_size
            except OSError:
                pass
    return total / (1024.0 * 1024.0)


def package_status(manifest: ManifestData) -> list[dict[str, object]]:
    rows: list[dict[str, object]] = []
    for pkg in manifest.packages:
        pkg_dir = manifest.root / pkg.rel_dir
        invalid_dir = pkg_dir.is_symlink() or pkg_dir.is_junction() or (pkg_dir.exists() and not pkg_dir.is_dir())
        if invalid_dir:
            state = "invalid staging directory"
        elif not pkg_dir.is_dir():
            if _find_rollback_backups(pkg_dir.parent, pkg.id):
                state = "interrupted (rollback backup present)"
            else:
                state = "missing"
        elif pkg.broadsword_key and not manifest.config_native_dirs[pkg.broadsword_key]:
            state = f"unstaged (empty {pkg.broadsword_key})"
        elif missing := verify_staged_tree(pkg_dir, pkg):
            state = f"incomplete ({len(missing)} issues, first: {missing[0]})"
        else:
            state = _receipt_state(pkg_dir, pkg)
        bridge_state = verify_bridge_layer(manifest, pkg)
        rows.append(
            {
                "id": pkg.id,
                "version": pkg.version,
                "license": pkg.license,
                "linkage": pkg.linkage,
                "platform": pkg.platform,
                "kind": pkg.kind,
                "rel_dir": pkg.rel_dir,
                "state": state,
                "bridge_state": bridge_state,
                "size_mb": 0.0 if invalid_dir else round(dir_size_mb(pkg_dir), 2),
                "sha256": pkg.sha256,
                "components": len(pkg.components),
                "optional": pkg.optional,
            }
        )
    return rows


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Broadsword native dependency manager")
    parser.add_argument("--root", type=Path, default=None, help="Repository root override")
    parser.add_argument("--manifest", type=str, default=None, help="Manifest path override (relative to root)")
    parser.add_argument(
        "--platform",
        type=str,
        default=None,
        help="Target platform override (e.g. linux-x86_64, windows-x86_64; default: host platform)",
    )
    sub = parser.add_subparsers(dest="cmd", required=True)

    sub.add_parser("verify-manifest", help="Validate forge.toml / broadsword.toml and native/manifest.toml")

    p_fetch = sub.add_parser("fetch", help="Download/stage, verify SHA-256, and stage package(s)")
    p_fetch.add_argument("target", help="Package id or `all`")
    p_fetch.add_argument("--force", action="store_true", help="Re-stage even if cached")
    p_fetch.add_argument(
        "--include-optional",
        action="store_true",
        help="Also fetch optional (`optional = true`) packages when target is `all`",
    )

    p_status = sub.add_parser("status", help="Show staging status and disk sizes")
    p_status.add_argument(
        "--strict",
        action="store_true",
        help="Exit non-zero unless all required packages (and any staged optional packages/bridges) are valid",
    )

    p_sanitize = sub.add_parser(
        "sanitize",
        help="Re-stage existing package(s) without excluded/GPL files via health check + rollback swap",
    )
    p_sanitize.add_argument("target", help="Package id or `all`")

    p_bridge_dir = sub.add_parser(
        "bridge-dir",
        help="Print the separate hashed bridge output directory for a package",
    )
    p_bridge_dir.add_argument("target", help="Package id")

    p_seal_bridge = sub.add_parser(
        "seal-bridge",
        help="Stage/seal compiled C++ bridge artifacts in the separate hashed bridge layer",
    )
    p_seal_bridge.add_argument("target", help="Package id")
    p_seal_bridge.add_argument(
        "--artifact",
        action="append",
        default=[],
        help="Optional compiled bridge file(s) to copy into the bridge output layer before sealing",
    )

    args = parser.parse_args(argv)
    try:
        manifest = verify_manifest(
            root=args.root,
            manifest_rel=args.manifest,
            target_platform=args.platform,
        )
        if args.cmd == "verify-manifest":
            print(
                f"verify-manifest: ok ({len(manifest.packages)} packages in {manifest.native_manifest}, "
                f"platform={manifest.platform})"
            )
            return 0

        if args.cmd == "fetch":
            if args.target == "all":
                if args.include_optional:
                    selected = list(manifest.packages)
                else:
                    selected = [p for p in manifest.packages if not p.optional]
                    for opt in manifest.packages:
                        if opt.optional:
                            print(f"{opt.id}: skipped (optional; pass --include-optional or fetch {opt.id})")
            else:
                selected = [p for p in manifest.packages if p.id == args.target]
                if not selected:
                    known = ", ".join(p.id for p in manifest.packages)
                    raise NativeDepsError(f"unknown package {args.target!r}; known: {known}")
            for pkg in selected:
                print(fetch_package(manifest, pkg, force=args.force))
            return 0

        if args.cmd == "sanitize":
            if args.target == "all":
                selected = [p for p in manifest.packages if (manifest.root / p.rel_dir).is_dir()]
            else:
                selected = [p for p in manifest.packages if p.id == args.target]
                if not selected:
                    known = ", ".join(p.id for p in manifest.packages)
                    raise NativeDepsError(f"unknown package {args.target!r}; known: {known}")
            for pkg in selected:
                print(sanitize_staged_package(manifest, pkg))
            return 0

        if args.cmd == "bridge-dir":
            print(bridge_output_dir(manifest, args.target))
            return 0

        if args.cmd == "seal-bridge":
            selected = [p for p in manifest.packages if p.id == args.target]
            if not selected:
                known = ", ".join(p.id for p in manifest.packages)
                raise NativeDepsError(f"unknown package {args.target!r}; known: {known}")
            receipt = seal_bridge_layer(manifest, selected[0], artifacts=args.artifact)
            print(
                f"{args.target}: bridge sealed ({len(receipt['files_sha256'])} file(s) in "
                f"{bridge_output_dir(manifest, args.target)})"
            )
            return 0

        if args.cmd == "status":
            rows = package_status(manifest)
            for row in rows:
                state_disp = f"{row['state']} (optional)" if row["optional"] else str(row["state"])
                bridge_disp = f"  bridge={row['bridge_state']}" if row["bridge_state"] != "absent" else ""
                print(
                    f"{row['id']:18s}  {row['version']:28s}  {row['license']:28s}  "
                    f"{row['linkage']:18s}  {state_disp:20s}  {row['size_mb']:7.2f} MB  {row['rel_dir']}{bridge_disp}"
                )
            for key, val in manifest.config_native_dirs.items():
                if not val:
                    print(f"{key:20s}  unstaged (empty in broadsword.toml)")
            if args.strict:
                failing: list[str] = []
                for row in rows:
                    if row["state"] != "staged" and not (row["optional"] and row["state"] == "missing"):
                        failing.append(f"{row['id']}={row['state']}")
                    elif row["bridge_state"] not in ("absent", "staged"):
                        failing.append(f"{row['id']}:bridge={row['bridge_state']}")
                if failing:
                    bad_desc = ", ".join(failing)
                    print(f"native_deps: ERROR: strict status failed: {bad_desc}", file=sys.stderr)
                    return 1
            return 0

    except NativeDepsError as err:
        print(f"native_deps: ERROR: {err}", file=sys.stderr)
        return 1

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
