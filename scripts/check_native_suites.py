"""Verify the required Windows native suites in one Cargo workspace test run."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys


# A deleted, substituted or weakened inventory row must not silently reduce coverage.
MINIMUM = {
    ("mediaio", "ffmpeg_native"): 5,
    ("audio-dsp", "plugin"): 8,
    ("debugger-profiler", "lldb_dap_e2e"): 6,
    ("debugger-profiler", "rust_debug"): 6,
    ("desktop-studio", "debug_panel"): 3,
    ("color", "ocio_native"): 6,
    ("brep-kernel", "occt_native"): 4,
    ("gis-core", "proj_gdal_native"): 5,
    ("scene", "openusd_bridge"): 4,
    ("mediaio", "denoise"): 4,
}
RUNNING = re.compile(r"\s*Running\s+(.+?)\s+\((.+)\)\s*")
COUNT = re.compile(r"running (\d+) tests?")
BAD_OUTCOME = re.compile(r"(?:test .+? \.\.\. )?(?:ignored|FAILED|skipped)\b")
SUMMARY = re.compile(
    r"test result: ok\. (\d+) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
    r"(?:; finished in [0-9]+(?:\.[0-9]+)?s)?"
)


def inventory(rows):
    required = {}
    if not isinstance(rows, list):
        raise ValueError("invalid native inventory")
    for row in rows:
        if not isinstance(row, list) or len(row) != 3:
            raise ValueError(f"invalid native suite: {row!r}")
        pkg, target, minimum = row
        if not all(isinstance(s, str) and re.fullmatch(r"\w[\w-]*", s, re.ASCII) for s in (pkg, target)):
            raise ValueError(f"invalid native selector: {row!r}")
        key = pkg, target
        if key in required or type(minimum) is not int or minimum < MINIMUM.get(key, 1):
            raise ValueError(f"duplicate or insufficient native suite: {row!r}")
        required[key] = minimum
    if missing := MINIMUM.keys() - required.keys():
        raise ValueError(f"missing required native suites: {sorted(missing)}")
    return required


def artifacts(metadata, messages, required):
    """Join opaque Cargo package IDs, never infer a package from a directory."""
    root = Path(metadata["workspace_root"]).resolve(strict=True)
    target_dir = Path(metadata["target_directory"]).resolve(strict=True)
    packages = {pkg["id"]: pkg for pkg in metadata["packages"]}
    tests = {}
    for package_id in metadata["workspace_members"]:
        package = packages[package_id]
        for target in package["targets"]:
            if target["kind"] == ["test"] and target["test"]:
                tests[package_id, target["name"]] = (package, target)
    result = {}
    for raw in messages:
        if not raw.startswith("{"):
            continue
        obj = json.loads(raw)
        if obj.get("reason") != "compiler-artifact" or not obj.get("executable"):
            continue
        target = obj["target"]
        if target["kind"] != ["test"] or not obj["profile"]["test"]:
            continue
        key = obj["package_id"], target["name"]
        if key not in tests:
            raise ValueError(f"unknown Cargo integration test: {key}")
        package, declared = tests[key]
        suite = package["name"], target["name"]
        if suite not in required:
            continue
        for reported, expected in ((obj["manifest_path"], package["manifest_path"]),
                                   (target["src_path"], declared["src_path"])):
            path = Path(reported).resolve(strict=True)
            if path != Path(expected).resolve(strict=True) or not path.is_relative_to(root):
                raise ValueError(f"unexpected source for {suite}: {reported}")
        output = Path(obj["executable"])
        if not any(output == Path(path) for path in obj.get("filenames", ())):
            raise ValueError(f"executable is not a declared output for {suite}: {output}")
        exe = output.resolve(strict=True)
        if not exe.is_file() or not exe.is_relative_to(target_dir):
            raise ValueError(f"unexpected executable for {suite}: {exe}")
        if exe in result or suite in result.values():
            raise ValueError(f"ambiguous native executable: {suite} at {exe}")
        result[exe] = suite
    if missing := required.keys() - set(result.values()):
        raise ValueError(f"missing native executable: {sorted(missing)}")
    return result


def fingerprints(executables):
    hashes = {}
    for exe in executables:
        with exe.open("rb") as fp:
            hashes[exe] = hashlib.file_digest(fp, "sha256").hexdigest()
    return hashes


def summaries(lines, executables, required):
    """A native run must have one test count and exactly one complete summary."""
    seen = {}
    active = None
    count = None
    names = {exe.name.casefold() for exe in executables}
    for raw in lines:
        line = raw.rstrip("\r\n")
        token = line.lstrip()
        if token.startswith(("Running ", "Doc-tests ")):
            if active is not None and active not in seen:
                raise ValueError(f"missing native summary for {active}")
            active = count = None
            if token.startswith("Doc-tests "):
                continue
            match = RUNNING.fullmatch(line)
            if not match:
                raise ValueError(f"unrecognized Cargo launch: {line}")
            exe = Path(match[2]).resolve()
            active = executables.get(exe)
            if active is not None and match[1].replace("\\", "/") != f"tests/{active[1]}.rs":
                raise ValueError(f"unexpected source label for {active}: {match[1]}")
            if active is None and exe.name.casefold() in names:
                raise ValueError(f"unexpected native executable path: {exe}")
            if active in seen:
                raise ValueError(f"repeated native run for {active}")
        elif active is not None and token.startswith("running "):
            match = COUNT.fullmatch(token)
            if not match or count is not None:
                raise ValueError(f"unexpected native test count for {active}: {line}")
            count = int(match[1])
        elif active is not None and BAD_OUTCOME.match(token):
            # Native stderr may split a successful "test name ... ok" across lines.
            raise ValueError(f"contradictory native test outcome for {active}: {line}")
        elif active is not None and token.startswith("test result:"):
            match = SUMMARY.fullmatch(token)
            if not match or active in seen or count != int(match[1]) or count < required[active]:
                raise ValueError(f"invalid native summary for {active}: {line}")
            # Keep active until the next Cargo boundary to reject unlabelled duplicates.
            seen[active] = count
    if missing := required.keys() - seen.keys():
        raise ValueError(f"missing native summary: {sorted(missing)}")
    return seen


def main():
    if not os.environ.get("FORGE_NATIVE_ROOT"):
        raise ValueError("FORGE_NATIVE_ROOT is required for native verification")
    required = inventory(json.loads(Path("native/integration_suites.json").read_bytes()))
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version=1"]
    ))
    cargo = ["cargo", "test", "--locked", "--workspace", "--color=never"]
    messages = subprocess.check_output(
        [*cargo, "--no-run", "--message-format=json"], encoding="utf-8"
    )
    executables = artifacts(metadata, messages.splitlines(), required)
    if "--inventory-only" in sys.argv[1:]:
        # Sharded CI: record each required native suite's binary and hash here; the
        # aggregate job checks the shard results against this report.
        report = {"suites": []}
        for exe, suite in sorted(executables.items(), key=lambda kv: kv[1]):
            report["suites"].append({
                "package": suite[0],
                "target": suite[1],
                "minimum": required[suite],
                "binary_id": f"{suite[0]}::{suite[1]}",
                "sha256": fingerprints([exe])[exe],
            })
            print(f"native suite {'::'.join(suite)}: minimum={required[suite]}, executable={exe}")
        if "--report" in sys.argv:
            Path(sys.argv[sys.argv.index("--report") + 1]).write_text(json.dumps(report, indent=1))
        return 0
    before = fingerprints(executables)
    lines = []
    # Run every test program, so one failure does not hide the ones after it.
    with subprocess.Popen([*cargo, "--no-fail-fast"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          encoding="utf-8", errors="replace") as proc:
        for line in proc.stdout:
            sys.stdout.write(line)
            lines.append(line)
        if rc := proc.wait():
            return rc
    counts = summaries(lines, executables, required)
    if fingerprints(executables) != before:
        raise ValueError("native test executable changed during workspace run")
    for exe, suite in executables.items():
        print(f"verified native suite {'::'.join(suite)}: passed={counts[suite]}, "
              f"ignored=0, sha256={before[exe]}, executable={exe}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
