# Forge Distribution License Pending Explicit User Authorization

**Status:** UNDECIDED / PENDING EXPLICIT USER AUTHORIZATION  
**Scope:** Forge 4-layer DAG workspace (`core/*`, `platform/*`, `domains/*/*`, `host/*`).

## Policy Notice

No outbound distribution license (such as `MIT`, `Apache-2.0`, `MIT OR Apache-2.0`, `BSL-1.0`, or proprietary/source-available terms) has been selected or committed for Forge.

Per Broadsword Governance Rule **R1 (No Unilateral License Selection)**:
- Automated agents and contributors **MUST NOT** create a `LICENSE` file or populate `package.license` in `Cargo.toml` / `workspace.package.license` without explicit written authorization from the repository owner.
- Until the repository owner selects and authorizes an outbound distribution license, all first-party Forge source code remains **all rights reserved by default** for outbound redistribution, while all resolved third-party crates, native C/C++ SDK dependencies, embedded NeDO weights, and test assets remain governed by their respective upstream licenses documented in [`THIRD_PARTY_NOTICES.md`](./THIRD_PARTY_NOTICES.md).

## What Requires Explicit User Authorization

1. **Outbound License Selection for Forge (`projects/forge`):**
   - Selection of the distribution license for first-party Forge crates (`publish = false`, `package.license` omitted until authorized).
2. **Release Packaging & Native Bundle Redistribution:**
   - Forge enforces ADR 0003 Option B2 / ADR 0005 (**zero GPL linkage**; permissive static/header/dynamic or unmodified dynamic LGPL only). Any binary redistribution must ship [`THIRD_PARTY_NOTICES.md`](./THIRD_PARTY_NOTICES.md) alongside unmodified dynamic LGPL shared libraries (`ffmpeg-lgpl`, `occt`, `proj-gdal`) and their upstream license files.

## Verified Third-Party Compliance

- Complete resolved third-party crate, native SDK, ML weight (`zhojyu/nedo`, `jethac/nedo-strix`), and fixture/asset attributions are recorded in [`THIRD_PARTY_NOTICES.md`](./THIRD_PARTY_NOTICES.md).
- Manifest policy and zero-GPL verification run via `python -I -B scripts/native_deps.py verify-manifest` (and `python -I -B scripts/check_licenses.py` from the Broadsword root).
