"""Verify, fetch, and inspect Wave B2-a wrap-first native dependencies (ADR 0003 / ADR 0005).

Python 3.13+ stdlib only. Zero hardcoded absolute paths.
Usage:
  python -I scripts/native_deps.py verify-manifest
  python -I scripts/native_deps.py fetch <id|all> [--force]
  python -I scripts/native_deps.py status [--strict]
"""

import sys

sys.dont_write_bytecode = True

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
from urllib.parse import urlparse
from urllib.request import Request, urlopen
import zipfile

PERMISSIVE_LICENSES = frozenset({
    "MIT",
    "BSD-3-Clause",
    "Apache-2.0",
    "Apache-2.0-with-LLVM-exception",
})

LGPL_LICENSES = frozenset({
    "LGPL-2.1",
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

BROADSWORD_NATIVE_DIR_KEYS = (
    "native_ffmpeg_dir",
    "native_ocio_dir",
    "native_clap_dir",
    "native_lldb_dap_dir",
)

RECEIPT_NAME = ".broadsword-native.json"
_HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$")
_PKG_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]*$")


class NativeDepsError(Exception):
    """Raised when manifest validation, path containment, checksum, or staging fails."""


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

    if lic in PERMISSIVE_LICENSES:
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


def load_broadsword_native_config(root: Path) -> tuple[str, str, dict[str, str]]:
    """Load and validate native_* keys from `<root>/broadsword.toml`."""
    cfg_path = root / "broadsword.toml"
    if not cfg_path.is_file():
        raise NativeDepsError(f"missing {cfg_path}")
    with cfg_path.open("rb") as f:
        data = tomllib.load(f)

    native_dir = validate_relative_path("broadsword.toml:native_dir", data.get("native_dir", ""))
    native_manifest = validate_relative_path("broadsword.toml:native_manifest", data.get("native_manifest", ""))

    pkg_dirs: dict[str, str] = {}
    for key in BROADSWORD_NATIVE_DIR_KEYS:
        if key not in data:
            raise NativeDepsError(f"broadsword.toml: missing required key `{key}`")
        val = validate_relative_path(f"broadsword.toml:{key}", data[key], allow_empty=True)
        if val and not is_strictly_under(val, native_dir):
            raise NativeDepsError(
                f"broadsword.toml:{key} = {val!r} must reside under native_dir ({native_dir!r})"
            )
        pkg_dirs[key] = val

    return native_dir, native_manifest, pkg_dirs


def _require_str_list(pkg_id: str, field: str, raw: object) -> tuple[str, ...]:
    if not isinstance(raw, list) or not raw:
        raise NativeDepsError(f"package {pkg_id!r}: `{field}` must be a non-empty list of strings")
    out: list[str] = []
    for idx, item in enumerate(raw):
        out.append(validate_relative_path(f"package {pkg_id!r}:{field}[{idx}]", item))
    return tuple(out)


def verify_manifest(
    root: Path | None = None,
    manifest_rel: str | None = None,
    *,
    allow_local_urls: bool = False,
) -> ManifestData:
    """Validate `broadsword.toml` native keys and `native/manifest.toml` schema + policy."""
    base = (root or repo_root()).resolve()
    native_dir, cfg_manifest, cfg_pkg_dirs = load_broadsword_native_config(base)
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

        url = entry.get("url", "")
        validate_url(pkg_id, url, allow_local_urls=allow_local_urls)

        sha256 = entry.get("sha256", "")
        if not isinstance(sha256, str) or not _HEX64_RE.match(sha256):
            raise NativeDepsError(f"package {pkg_id!r}: `sha256` must be 64 hex characters (got {sha256!r})")

        rel_dir = validate_relative_path(f"package {pkg_id!r}:rel_dir", entry.get("rel_dir", ""))
        if not is_strictly_under(rel_dir, native_dir):
            raise NativeDepsError(
                f"package {pkg_id!r}: rel_dir {rel_dir!r} must be strictly inside native_dir {native_dir!r}"
            )
        if rel_dir in seen_dirs:
            raise NativeDepsError(f"package {pkg_id!r}: duplicate rel_dir {rel_dir!r}")
        seen_dirs.add(rel_dir)

        strip_prefix = validate_relative_path(
            f"package {pkg_id!r}:strip_prefix", entry.get("strip_prefix", ""), allow_empty=True
        )

        broadsword_key = entry.get("broadsword_key", "")
        if broadsword_key:
            if broadsword_key not in cfg_pkg_dirs:
                raise NativeDepsError(
                    f"package {pkg_id!r}: unknown broadsword_key {broadsword_key!r}; "
                    f"expected one of {list(BROADSWORD_NATIVE_DIR_KEYS)}"
                )
            if cfg_pkg_dirs[broadsword_key] and cfg_pkg_dirs[broadsword_key] != rel_dir:
                raise NativeDepsError(
                    f"package {pkg_id!r}: broadsword.toml `{broadsword_key}` ({cfg_pkg_dirs[broadsword_key]!r}) "
                    f"does not match manifest rel_dir ({rel_dir!r})"
                )

        license_files = _require_str_list(pkg_id, "license_files", entry.get("license_files"))
        required_paths = _require_str_list(pkg_id, "required_paths", entry.get("required_paths"))

        packages.append(
            PackageSpec(
                id=pkg_id,
                version=version,
                license=lic,
                linkage=linkage,
                url=url,
                sha256=sha256.lower(),
                rel_dir=rel_dir,
                strip_prefix=strip_prefix,
                broadsword_key=broadsword_key,
                license_files=license_files,
                required_paths=required_paths,
            )
        )

    return ManifestData(
        root=base,
        native_dir=native_dir,
        native_manifest=mf_rel,
        config_native_dirs=cfg_pkg_dirs,
        packages=tuple(packages),
    )


def _strip_archive_member(member_name: str, strip_prefix: str) -> str | None:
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
        else:
            raise NativeDepsError(
                f"archive member {member_name!r} does not start with expected strip_prefix {strip_prefix!r}"
            )
    return validate_relative_path(f"archive member {member_name!r}", clean)


def _extract_zip(archive: Path, dest_dir: Path, strip_prefix: str) -> None:
    with zipfile.ZipFile(archive, "r") as zf:
        for info in zf.infolist():
            mode = (info.external_attr >> 16) & 0o170000
            if mode == 0o120000:
                raise NativeDepsError(f"archive symlink {info.filename!r} is forbidden")
            if info.is_dir():
                rel = _strip_archive_member(info.filename, strip_prefix)
                if rel:
                    (dest_dir / rel).mkdir(parents=True, exist_ok=True)
                continue
            rel = _strip_archive_member(info.filename, strip_prefix)
            if not rel:
                continue
            target = (dest_dir / rel).resolve()
            if not target.is_relative_to(dest_dir.resolve()):
                raise NativeDepsError(f"archive member {info.filename!r} escapes destination")
            target.parent.mkdir(parents=True, exist_ok=True)
            with zf.open(info, "r") as src, target.open("wb") as dst:
                shutil.copyfileobj(src, dst, length=1024 * 1024)


def _extract_tar(archive: Path, dest_dir: Path, strip_prefix: str) -> None:
    with tarfile.open(archive, "r:*") as tf:
        for member in tf.getmembers():
            if member.issym() or member.islnk() or member.ischr() or member.isblk() or member.isfifo():
                raise NativeDepsError(f"archive special/link member {member.name!r} is forbidden")
            rel = _strip_archive_member(member.name, strip_prefix)
            if not rel:
                continue
            target = (dest_dir / rel).resolve()
            if not target.is_relative_to(dest_dir.resolve()):
                raise NativeDepsError(f"archive member {member.name!r} escapes destination")
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            elif member.isfile():
                target.parent.mkdir(parents=True, exist_ok=True)
                src = tf.extractfile(member)
                if src is None:
                    raise NativeDepsError(f"unable to read archive member {member.name!r}")
                with src, target.open("wb") as dst:
                    shutil.copyfileobj(src, dst, length=1024 * 1024)


def _extract_7z_via_tar(archive: Path, dest_dir: Path, strip_prefix: str) -> None:
    tar_bin = shutil.which("tar")
    if not tar_bin:
        raise NativeDepsError("7z extraction requires `tar` (bsdtar) on PATH")
    listing = subprocess.run([tar_bin, "-tf", str(archive)], capture_output=True, text=True, check=False)
    if listing.returncode != 0:
        raise NativeDepsError(f"failed to list 7z archive {archive.name}: {listing.stderr.strip()}")
    for line in listing.stdout.splitlines():
        if line.strip():
            _strip_archive_member(line.strip(), strip_prefix)
    cmd = [tar_bin, "-xf", str(archive), "-C", str(dest_dir)]
    if strip_prefix:
        depth = len(strip_prefix.split("/"))
        cmd.append(f"--strip-components={depth}")
    res = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise NativeDepsError(f"failed to extract 7z archive {archive.name}: {res.stderr.strip()}")


def extract_archive(archive: Path, dest_dir: Path, strip_prefix: str) -> None:
    name = archive.name.lower()
    if name.endswith(".zip"):
        _extract_zip(archive, dest_dir, strip_prefix)
    elif name.endswith((".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.bz2", ".tbz2", ".tar")):
        _extract_tar(archive, dest_dir, strip_prefix)
    elif name.endswith(".7z"):
        _extract_7z_via_tar(archive, dest_dir, strip_prefix)
    else:
        raise NativeDepsError(f"unsupported archive format for {archive.name!r}")


def _download_and_verify(url: str, expected_sha256: str, scratch_dir: Path) -> Path:
    """Download `url` into `scratch_dir`, verify SHA-256, and return path to temp archive."""
    scratch_dir.mkdir(parents=True, exist_ok=True)
    suffix = "".join(Path(urlparse(url).path).suffixes[-2:]) or ".bin"
    fd, tmp_name = tempfile.mkstemp(prefix="native-dl-", suffix=suffix, dir=str(scratch_dir))
    os.close(fd)
    tmp_path = Path(tmp_name)
    hasher = hashlib.sha256()
    try:
        req = Request(url, headers={"User-Agent": "Broadsword-native-deps/1.0"})
        with urlopen(req, timeout=120) as resp, tmp_path.open("wb") as out:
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
    except Exception:
        tmp_path.unlink(missing_ok=True)
        raise


def verify_staged_tree(pkg_dir: Path, pkg: PackageSpec) -> list[str]:
    """Return list of missing or empty required_paths / license_files under `pkg_dir`."""
    missing: list[str] = []
    if not pkg_dir.is_dir():
        return ["<dir missing>"]
    for rel in (*pkg.license_files, *pkg.required_paths):
        p = pkg_dir / rel
        if not p.is_file() or p.stat().st_size == 0:
            missing.append(rel)
    return missing


def _receipt_matches(pkg_dir: Path, pkg: PackageSpec) -> bool:
    receipt_path = pkg_dir / RECEIPT_NAME
    if not receipt_path.is_file():
        return False
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return False
    return (
        receipt.get("id") == pkg.id
        and receipt.get("version") == pkg.version
        and receipt.get("sha256") == pkg.sha256
        and receipt.get("license") == pkg.license
        and receipt.get("linkage") == pkg.linkage
    )


def fetch_package(
    manifest: ManifestData,
    pkg: PackageSpec,
    *,
    force: bool = False,
) -> str:
    """Fetch, verify, and stage `pkg` into `<root>/<pkg.rel_dir>`. Returns status summary."""
    target_dir = manifest.root / pkg.rel_dir
    if not force and target_dir.is_dir():
        if _receipt_matches(target_dir, pkg) and not verify_staged_tree(target_dir, pkg):
            return f"{pkg.id}: cached ({pkg.version})"

    scratch_dir = manifest.root / "scratch" / "native-downloads"
    archive_path = _download_and_verify(pkg.url, pkg.sha256, scratch_dir)
    staging_parent = target_dir.parent
    staging_parent.mkdir(parents=True, exist_ok=True)
    staging_dir = Path(
        tempfile.mkdtemp(prefix=f".staging-{pkg.id}-", dir=str(staging_parent))
    )
    try:
        extract_archive(archive_path, staging_dir, pkg.strip_prefix)
        missing = verify_staged_tree(staging_dir, pkg)
        if missing:
            raise NativeDepsError(
                f"package {pkg.id!r}: staged tree missing required/license files: {missing}"
            )
        receipt = {
            "id": pkg.id,
            "version": pkg.version,
            "license": pkg.license,
            "linkage": pkg.linkage,
            "sha256": pkg.sha256,
            "url": pkg.url,
            "rel_dir": pkg.rel_dir,
        }
        (staging_dir / RECEIPT_NAME).write_text(
            json.dumps(receipt, indent=2) + "\n", encoding="utf-8"
        )
        if target_dir.exists():
            shutil.rmtree(target_dir)
        os.replace(staging_dir, target_dir)
        return f"{pkg.id}: staged ({pkg.version})"
    except Exception:
        shutil.rmtree(staging_dir, ignore_errors=True)
        raise
    finally:
        archive_path.unlink(missing_ok=True)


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
        missing = verify_staged_tree(pkg_dir, pkg)
        if not pkg_dir.is_dir():
            state = "missing"
        elif missing:
            state = f"incomplete ({len(missing)} missing)"
        elif not _receipt_matches(pkg_dir, pkg):
            state = "stale"
        else:
            state = "staged"
        rows.append(
            {
                "id": pkg.id,
                "version": pkg.version,
                "license": pkg.license,
                "linkage": pkg.linkage,
                "rel_dir": pkg.rel_dir,
                "state": state,
                "size_mb": round(dir_size_mb(pkg_dir), 2),
                "sha256": pkg.sha256,
            }
        )
    return rows


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Broadsword native dependency manager")
    parser.add_argument("--root", type=Path, default=None, help="Repository root override")
    parser.add_argument("--manifest", type=str, default=None, help="Manifest path override (relative to root)")
    sub = parser.add_subparsers(dest="cmd", required=True)

    sub.add_parser("verify-manifest", help="Validate broadsword.toml and native/manifest.toml")

    p_fetch = sub.add_parser("fetch", help="Download, verify SHA-256, and stage package(s)")
    p_fetch.add_argument("target", help="Package id or `all`")
    p_fetch.add_argument("--force", action="store_true", help="Re-download and re-stage even if cached")

    p_status = sub.add_parser("status", help="Show staging status and disk sizes")
    p_status.add_argument("--strict", action="store_true", help="Exit non-zero unless all packages are staged")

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
                selected = list(manifest.packages)
            else:
                selected = [p for p in manifest.packages if p.id == args.target]
                if not selected:
                    known = ", ".join(p.id for p in manifest.packages)
                    raise NativeDepsError(f"unknown package {args.target!r}; known: {known}")
            for pkg in selected:
                print(fetch_package(manifest, pkg, force=args.force))
            return 0

        if args.cmd == "status":
            rows = package_status(manifest)
            for row in rows:
                print(
                    f"{row['id']:12s}  {row['version']:28s}  {row['license']:28s}  "
                    f"{row['linkage']:14s}  {row['state']:10s}  {row['size_mb']:7.2f} MB  {row['rel_dir']}"
                )
            for key, val in manifest.config_native_dirs.items():
                if not val:
                    print(f"{key:20s}  unstaged (empty in broadsword.toml)")
            if args.strict and any(row["state"] != "staged" for row in rows):
                return 1
            return 0

    except NativeDepsError as err:
        print(f"native_deps: ERROR: {err}", file=sys.stderr)
        return 1

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
