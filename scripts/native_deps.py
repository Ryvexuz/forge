"""Verify, fetch, and inspect Wave B2 wrap-first native dependencies (ADR 0003 / ADR 0005).

Python 3.13+ stdlib only. Zero hardcoded absolute paths.
Usage:
  python -I scripts/native_deps.py verify-manifest
  python -I scripts/native_deps.py fetch <id|all> [--force]
  python -I scripts/native_deps.py status [--strict]
"""

import sys

sys.dont_write_bytecode = True

import argparse
from collections.abc import Iterator
from dataclasses import dataclass
import fnmatch
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import time
import tomllib
from urllib.error import HTTPError, URLError
from urllib.parse import urlparse
from urllib.request import Request, urlopen
import zipfile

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

VALID_LINKAGES = frozenset({
    "header-only",
    "dynamic-lgpl",
    "dynamic-permissive",
    "tool-process",
})

OPTIONAL_NATIVE_DIR_KEYS = frozenset({
    "native_openusd_dir",
    "native_oidn_dir",
    "native_embree_dir",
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
    "native_embree_dir",
)

RECEIPT_NAME = ".broadsword-native.json"
_HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$")
_PKG_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]*$")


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


@dataclass(frozen=True)
class ManifestData:
    root: Path
    native_dir: str
    native_manifest: str
    config_native_dirs: dict[str, str]
    packages: tuple[PackageSpec, ...]


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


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


def validate_license_and_linkage(pkg_id: str, lic: str, linkage: str) -> None:
    """Enforce ADR 0003 / ADR 0005 license allow-list and dynamic-only LGPL rule."""
    if not isinstance(linkage, str) or linkage not in VALID_LINKAGES:
        raise NativeDepsError(
            f"package {pkg_id!r}: invalid linkage {linkage!r}; expected one of {sorted(VALID_LINKAGES)}"
        )
    if not isinstance(lic, str) or not lic.strip():
        raise NativeDepsError(f"package {pkg_id!r}: missing license")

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
    if not isinstance(raw, list) or not raw:
        raise NativeDepsError(f"package {pkg_id!r}: `health_checks` must be a non-empty list of command lists")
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


def _bundle_sha256(components: tuple[ComponentSpec, ...]) -> str:
    payload = json.dumps(
        [{"id": c.id, "version": c.version, "sha256": c.sha256} for c in components],
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def verify_manifest(
    root: Path | None = None,
    manifest_rel: str | None = None,
    *,
    allow_local_urls: bool = False,
) -> ManifestData:
    """Validate `forge.toml` / `broadsword.toml` native keys and `native/manifest.toml` schema + policy."""
    base = (root or repo_root()).resolve()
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

        version = entry.get("version")
        if not isinstance(version, str) or not version.strip():
            raise NativeDepsError(f"package {pkg_id!r}: `version` must be a non-empty string")

        lic = entry.get("license", "")
        linkage = entry.get("linkage", "")
        validate_license_and_linkage(pkg_id, lic, linkage)

        rel_dir = validate_relative_path(f"package {pkg_id!r}:rel_dir", entry.get("rel_dir", ""))
        if not is_strictly_under(rel_dir, native_dir):
            raise NativeDepsError(
                f"package {pkg_id!r}: rel_dir {rel_dir!r} must be strictly inside native_dir {native_dir!r}"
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

        license_files = _require_str_list(pkg_id, "license_files", entry.get("license_files"))
        required_paths = _require_str_list(pkg_id, "required_paths", entry.get("required_paths"))
        health_checks = _optional_health_checks(pkg_id, entry)
        optional = entry.get("optional", False)
        if not isinstance(optional, bool):
            raise NativeDepsError(f"package {pkg_id!r}: `optional` must be a boolean")

        raw_components = entry.get("components")
        if raw_components is not None:
            if "url" in entry or "sha256" in entry:
                raise NativeDepsError(
                    f"package {pkg_id!r}: bundle with `components` must not set top-level `url` or `sha256`"
                )
            if not isinstance(raw_components, list) or not raw_components:
                raise NativeDepsError(f"package {pkg_id!r}: `components` must be a non-empty array of tables")
            comps: list[ComponentSpec] = []
            comp_ids: set[str] = set()
            for c_idx, raw_c in enumerate(raw_components):
                comp = _parse_component(pkg_id, c_idx, raw_c, allow_local_urls=allow_local_urls)
                if comp.id in comp_ids:
                    raise NativeDepsError(f"package {pkg_id!r}: duplicate component id {comp.id!r}")
                if comp.linkage == "dynamic-lgpl" and linkage != "dynamic-lgpl":
                    raise NativeDepsError(
                        f"package {pkg_id!r}: bundle linkage is {linkage!r} but component {comp.id!r} "
                        f"requires 'dynamic-lgpl'"
                    )
                comp_ids.add(comp.id)
                comps.append(comp)
            components = tuple(comps)
            url = ""
            sha256 = _bundle_sha256(components)
            strip_prefix = ""
            include_paths: tuple[str, ...] = ()
            exclude_paths = _optional_exclude_filter(pkg_id, entry)
            info_paths: tuple[str, ...] = ()
        else:
            url = entry.get("url", "")
            validate_url(pkg_id, url, allow_local_urls=allow_local_urls)
            sha256 = entry.get("sha256", "")
            if not isinstance(sha256, str) or not _HEX64_RE.match(sha256):
                raise NativeDepsError(f"package {pkg_id!r}: `sha256` must be 64 hex characters (got {sha256!r})")
            sha256 = sha256.lower()
            strip_prefix = validate_relative_path(
                f"package {pkg_id!r}:strip_prefix", entry.get("strip_prefix", ""), allow_empty=True
            )
            include_paths = _optional_path_filter(pkg_id, entry)
            exclude_paths = _optional_exclude_filter(pkg_id, entry)
            info_paths = _optional_info_paths(pkg_id, entry)
            components = ()

        packages.append(
            PackageSpec(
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
            )
        )

    return ManifestData(
        root=base,
        native_dir=native_dir,
        native_manifest=mf_rel,
        config_native_dirs=cfg_pkg_dirs,
        packages=tuple(packages),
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


def _tar_supports_zstd(tar_bin: str) -> bool:
    res = subprocess.run(
        [tar_bin, "--version"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    ver = (res.stdout or "") + "\n" + (res.stderr or "")
    ver_lower = ver.lower()
    return "libzstd" in ver_lower or "zstd" in ver_lower or "gnu tar" in ver_lower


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


def _extract_zip(
    archive: Path,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
) -> None:
    matched_any = False
    with zipfile.ZipFile(archive, "r") as zf:
        for info in zf.infolist():
            mode = (info.external_attr >> 16) & 0o170000
            if mode == 0o120000:
                raise NativeDepsError(f"archive symlink {info.filename!r} is forbidden")
            if info.is_dir():
                rel = _strip_archive_member(info.filename, strip_prefix, allow_skip_prefix=bool(include_paths))
                if rel and not include_paths and not _matches_exclude(rel, exclude_paths):
                    (dest_dir / rel).mkdir(parents=True, exist_ok=True)
                continue
            rel = _strip_archive_member(info.filename, strip_prefix, allow_skip_prefix=bool(include_paths))
            if not rel:
                continue
            if not _should_extract(rel, include_paths, exclude_paths):
                continue
            matched_any = True
            target = (dest_dir / rel).resolve()
            if not target.is_relative_to(dest_dir.resolve()):
                raise NativeDepsError(f"archive member {info.filename!r} escapes destination")
            target.parent.mkdir(parents=True, exist_ok=True)
            with zf.open(info, "r") as src, target.open("wb") as dst:
                shutil.copyfileobj(src, dst, length=1024 * 1024)
    if include_paths and not matched_any:
        raise NativeDepsError(f"archive {archive.name!r}: no members matched include_paths {list(include_paths)}")


def _extract_tar(
    archive: Path,
    dest_dir: Path,
    strip_prefix: str,
    include_paths: tuple[str, ...] = (),
    exclude_paths: tuple[str, ...] = (),
) -> None:
    matched_any = False
    with tarfile.open(archive, "r:*") as tf:
        for member in tf.getmembers():
            if member.issym() or member.islnk() or member.ischr() or member.isblk() or member.isfifo():
                raise NativeDepsError(f"archive special/link member {member.name!r} is forbidden")
            rel = _strip_archive_member(member.name, strip_prefix, allow_skip_prefix=bool(include_paths))
            if not rel:
                continue
            if not _should_extract(rel, include_paths, exclude_paths):
                continue
            target = (dest_dir / rel).resolve()
            if not target.is_relative_to(dest_dir.resolve()):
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
    if include_paths and not matched_any:
        raise NativeDepsError(f"archive {archive.name!r}: no members matched include_paths {list(include_paths)}")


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
            _inspect_and_extract_cli_tar(
                dec_tar,
                dest_dir,
                strip_prefix,
                include_paths,
                exclude_paths,
                zstd=False,
                fmt_label=fmt_label,
            )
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
        if mode_tok and mode_tok[0] in ("l", "h", "c", "b", "p"):
            raise NativeDepsError(
                f"{fmt_label} archive special/link member is forbidden: {stripped}"
            )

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

    dest_resolved = dest_dir.resolve()
    if not strip_prefix and not include_paths and not exclude_paths:
        res = subprocess.run(
            [tar_bin, *zstd_flags, "-xf", str(archive), "-C", str(dest_dir)],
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
        return

    with tempfile.TemporaryDirectory(prefix=".tar-ext-", dir=str(dest_dir.parent)) as tmp_str:
        tmp_ext = Path(tmp_str)
        cmd = [tar_bin, *zstd_flags, "-xf", str(archive), "-C", str(tmp_ext)]
        res = subprocess.run(
            cmd,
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
        matched_files = 0
        for root_dir, _, files in os.walk(tmp_ext):
            for fname in files:
                src = Path(root_dir) / fname
                if src.is_symlink():
                    raise NativeDepsError(f"extracted symlink {src!r} is forbidden")
                rel_raw = src.relative_to(tmp_ext).as_posix()
                rel = _strip_archive_member(rel_raw, strip_prefix, allow_skip_prefix=bool(include_paths))
                if not rel or not _should_extract(rel, include_paths, exclude_paths):
                    continue
                target = (dest_dir / rel).resolve()
                if not target.is_relative_to(dest_resolved):
                    raise NativeDepsError(f"archive member {rel_raw!r} escapes destination")
                target.parent.mkdir(parents=True, exist_ok=True)
                os.replace(src, target)
                matched_files += 1
        if include_paths and matched_files == 0:
            raise NativeDepsError(
                f"{fmt_label} archive {archive.name!r}: no files matched include_paths {list(include_paths)}"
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
    with zipfile.ZipFile(archive, "r") as zf:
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
                with zf.open(member_name, "r") as src, inner_path.open("wb") as dst:
                    shutil.copyfileobj(src, dst, length=1024 * 1024)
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
                    with zf.open(member_name, "r") as src, inner_path.open("wb") as dst:
                        shutil.copyfileobj(src, dst, length=1024 * 1024)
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
        _inspect_and_extract_cli_tar(
            archive, dest_dir, strip_prefix, include_paths, exclude_paths, zstd=True, fmt_label="tar.zst"
        )
    elif name.endswith(".conda"):
        _extract_conda(archive, dest_dir, strip_prefix, include_paths, exclude_paths, info_paths, comp_id)
    elif name.endswith(".7z"):
        _inspect_and_extract_cli_tar(
            archive, dest_dir, strip_prefix, include_paths, exclude_paths, zstd=False, fmt_label="7z"
        )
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
    for rel in (*pkg.license_files, *pkg.required_paths):
        p = pkg_dir / rel
        if not p.is_file() or p.stat().st_size == 0:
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


def _build_receipt(pkg: PackageSpec) -> dict[str, object]:
    receipt: dict[str, object] = {
        "id": pkg.id,
        "version": pkg.version,
        "license": pkg.license,
        "linkage": pkg.linkage,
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
    if pkg.components:
        receipt["components"] = _receipt_components(pkg)
    else:
        receipt["url"] = pkg.url
    return receipt


def _unique_fields(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate receipt key")
    return result


def _receipt_files(pkg_dir: Path, pkg: PackageSpec) -> dict[str, str]:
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
        del metadata["extraction"]
        if receipt == metadata:
            raise NativeDepsError("unverified (legacy receipt lacks extraction recipe and staged file hashes)")
    files = receipt.pop("files_sha256", None)
    if receipt != metadata:
        raise NativeDepsError("stale")
    if not isinstance(files, dict) or not files or not all(
        isinstance(value, str) and _HEX64_RE.fullmatch(value) for value in files.values()
    ):
        raise NativeDepsError("malformed receipt file hashes")
    return files


def _staged_files(pkg_dir: Path) -> Iterator[tuple[str, Path]]:
    """Enumerate actual files only. Never use receipt keys as filesystem paths."""
    def fail(error: OSError) -> None:
        raise error

    for root, dirs, names in pkg_dir.walk(on_error=fail):
        for name in (*dirs, *names):
            path = root / name
            if path.is_symlink() or path.is_junction():
                raise NativeDepsError(f"forbidden staged link: {path}")
        for name in names:
            path = root / name
            if not path.is_file():
                raise NativeDepsError(f"not a regular staged file: {path}")
            if path != pkg_dir / RECEIPT_NAME:
                yield path.relative_to(pkg_dir).as_posix(), path


def _file_hashes(pkg_dir: Path, expected: dict[str, str] | None = None) -> dict[str, str]:
    """Stamp a verified extraction, or check the entire staged tree against its receipt."""
    hashes = {}
    for rel, path in _staged_files(pkg_dir):
        if expected is not None and rel not in expected:
            raise NativeDepsError(f"unexpected staged file: {rel}")
        with path.open("rb") as stream:
            hashes[rel] = hashlib.file_digest(stream, "sha256").hexdigest()
        if expected is not None and hashes[rel] != expected[rel]:
            raise NativeDepsError(f"staged SHA-256 mismatch: {rel}")
    if expected is not None and len(hashes) != len(expected):
        raise NativeDepsError(f"missing staged file: {min(expected.keys() - hashes.keys())}")
    return hashes


def _receipt_state(pkg_dir: Path, pkg: PackageSpec) -> str:
    try:
        _file_hashes(pkg_dir, _receipt_files(pkg_dir, pkg))
    except NativeDepsError as exc:
        return str(exc)
    except OSError as exc:
        return f"unreadable staged files: {exc}"
    return "staged"


def _receipt_matches(pkg_dir: Path, pkg: PackageSpec) -> bool:
    return _receipt_state(pkg_dir, pkg) == "staged"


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
    bin_dir = staging_dir / "bin"
    if bin_dir.is_dir():
        env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
    for cmd_tuple in pkg.health_checks:
        exe = (staging_dir / cmd_tuple[0]).resolve()
        if not exe.is_relative_to(staging_dir.resolve()) or not exe.is_file():
            raise NativeDepsError(
                f"package {pkg.id!r}: health check executable missing in staged tree: {cmd_tuple[0]}"
            )
        res = subprocess.run(
            [str(exe), *cmd_tuple[1:]],
            cwd=str(staging_dir),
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
) -> None:
    """Validate `staging_dir`, run health checks, and atomically swap over `target_dir` with rollback backup."""
    missing = verify_staged_tree(staging_dir, pkg)
    if missing:
        raise NativeDepsError(
            f"package {pkg.id!r}: staged tree missing required/license files or has forbidden paths: {missing}"
        )
    files = _file_hashes(staging_dir, expected_files)
    _run_pkg_health_checks(staging_dir, pkg)
    if health_check is not None:
        health_check(staging_dir)
    if pkg.health_checks or health_check is not None:
        _file_hashes(staging_dir, files)

    receipt = _build_receipt(pkg)
    receipt["files_sha256"] = files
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
        if pkg.components:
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

        _atomic_swap_with_rollback(staging_dir, target_dir, pkg, health_check=health_check)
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
    expected = _receipt_files(target_dir, pkg)
    if not verify_staged_tree(target_dir, pkg) and _receipt_matches(target_dir, pkg):
        _run_pkg_health_checks(target_dir, pkg)
        return f"{pkg.id}: clean ({pkg.version})"

    staging_parent = target_dir.parent
    staging_dir = Path(
        tempfile.mkdtemp(prefix=f".staging-{pkg.id}-", dir=str(staging_parent))
    )
    removed = 0
    try:
        for rel, src in _staged_files(target_dir):
            if _matches_exclude(rel, pkg.exclude_paths) or rel in _GPL_FORBIDDEN_SENTINELS:
                removed += 1
                continue
            if rel not in expected:
                raise NativeDepsError(f"unexpected staged file: {rel}")
            dst = staging_dir / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)
        _atomic_swap_with_rollback(
            staging_dir, target_dir, pkg, health_check=health_check, expected_files=expected
        )
        return f"{pkg.id}: sanitized ({removed} excluded file(s) removed)"
    except Exception:
        shutil.rmtree(staging_dir, ignore_errors=True)
        raise


def dir_size_mb(path: Path) -> float:
    if not path.exists():
        return 0.0
    total = 0
    for root, _, files in os.walk(path):
        for name in files:
            try:
                total += (Path(root) / name).stat().st_size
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
        rows.append(
            {
                "id": pkg.id,
                "version": pkg.version,
                "license": pkg.license,
                "linkage": pkg.linkage,
                "rel_dir": pkg.rel_dir,
                "state": state,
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
    sub = parser.add_subparsers(dest="cmd", required=True)

    sub.add_parser("verify-manifest", help="Validate forge.toml / broadsword.toml and native/manifest.toml")

    p_fetch = sub.add_parser("fetch", help="Download, verify SHA-256, and stage package(s)")
    p_fetch.add_argument("target", help="Package id or `all`")
    p_fetch.add_argument("--force", action="store_true", help="Re-download and re-stage even if cached")
    p_fetch.add_argument(
        "--include-optional",
        action="store_true",
        help="Also fetch optional (`optional = true`) packages when target is `all`",
    )

    p_status = sub.add_parser("status", help="Show staging status and disk sizes")
    p_status.add_argument(
        "--strict",
        action="store_true",
        help="Exit non-zero unless all required packages (and any staged optional packages) are valid",
    )

    p_sanitize = sub.add_parser(
        "sanitize",
        help="Re-stage existing package(s) without excluded/GPL files via health check + rollback swap",
    )
    p_sanitize.add_argument("target", help="Package id or `all`")

    args = parser.parse_args(argv)
    try:
        manifest = verify_manifest(root=args.root, manifest_rel=args.manifest)
        if args.cmd == "verify-manifest":
            print(
                f"verify-manifest: ok ({len(manifest.packages)} packages in {manifest.native_manifest})"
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

        if args.cmd == "status":
            rows = package_status(manifest)
            for row in rows:
                state_disp = f"{row['state']} (optional)" if row["optional"] else str(row["state"])
                print(
                    f"{row['id']:18s}  {row['version']:28s}  {row['license']:28s}  "
                    f"{row['linkage']:18s}  {state_disp:20s}  {row['size_mb']:7.2f} MB  {row['rel_dir']}"
                )
            for key, val in manifest.config_native_dirs.items():
                if not val:
                    print(f"{key:20s}  unstaged (empty in broadsword.toml)")
            if args.strict:
                failing = [
                    row for row in rows
                    if row["state"] != "staged" and not (row["optional"] and row["state"] == "missing")
                ]
                if failing:
                    bad_desc = ", ".join(f"{r['id']}={r['state']}" for r in failing)
                    print(f"native_deps: ERROR: strict status failed: {bad_desc}", file=sys.stderr)
                    return 1
            return 0

    except NativeDepsError as err:
        print(f"native_deps: ERROR: {err}", file=sys.stderr)
        return 1

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
