"""Aggregate the sharded Windows suite into one pass/fail result.

Checks that every shard reported, that no test failed, that the shards together
ran every non-ignored archived test exactly once, that the harness = false
binaries run by the build job passed, and that each required native suite
reached its minimum count with zero ignored tests. Workspace tests marked
ignored stay ignored, as they did under cargo test.
"""

import argparse
import json
import os
from pathlib import Path
import sys


def load_jsonl(path):
    raw = path.read_bytes()
    text = None
    for enc in ('utf-8-sig', 'utf-16'):
        try:
            text = raw.decode(enc)
            break
        except UnicodeDecodeError:
            continue
    if text is None:
        raise ValueError(f'cannot decode {path}')
    events = []
    for line in text.splitlines():
        line = line.strip()
        if line.startswith('{'):
            events.append(json.loads(line))
    return events


def find(root, name):
    return sorted(Path(root).rglob(name))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--results', required=True)
    ap.add_argument('--shards', type=int, required=True)
    args = ap.parse_args()
    problems = []

    for job in ('BUILD_RESULT', 'TEST_RESULT', 'DOCTEST_RESULT'):
        value = os.environ.get(job, 'missing')
        print(f'{job}={value}')
        if value != 'success':
            problems.append(f'{job} is {value}')

    lists = find(args.results, 'nextest-list.json')
    inventories = find(args.results, 'native-inventory.json')
    expected = {}
    if not lists or not inventories:
        problems.append('missing archive test list or native inventory from the build job')
    else:
        listing = json.loads(lists[0].read_bytes().decode('utf-8-sig'))
        for suite in listing['rust-suites'].values():
            if suite.get('status') == 'skipped':
                continue
            # libtest JSON names are package::binary-name$test. For lib tests the
            # binary name is the package; for bin tests it is the bin name.
            prefix = f"{suite['package-name']}::{suite['binary-name']}"
            for case, info in suite['testcases'].items():
                expected[f'{prefix}${case}'] = bool(info.get('ignored'))

    # Windows CI never downloads Pixar's Kitchen_set. #269 added a Forge Atelier
    # counterpart for each legacy test; require those counterparts instead.
    atelier = {
        'scene::openusd_bridge$kitchen_set_and_instanced_full_composition':
            'scene::openusd_bridge$original_atelier_stage_and_instanced_full_composition',
        'scene::usd_backend$kitchen_set_loads_via_unified_usd_backend':
            'scene::usd_backend$original_atelier_stage_loads_via_unified_usd_backend',
        'scene::usd_backend$usd_backend_selector_policy_and_fallback_work_cleanly':
            'scene::usd_backend$original_atelier_usd_backend_selector_policy_and_fallback_work_cleanly',
        'scene::usd_backend$pixar_native_live_load_and_auto_selector_match_pure_rust_parity':
            'scene::usd_backend$original_atelier_pixar_native_live_load_and_auto_selector_match_pure_rust_parity',
    }
    for legacy, replacement in atelier.items():
        if legacy in expected:
            del expected[legacy]
            print(f'Kitchen_set test excluded from Windows CI: {legacy}')
            if replacement not in expected or expected[replacement]:
                problems.append(f'missing runnable Forge Atelier replacement: {replacement}')

    seen = {}
    failed = []
    ignored_events = []
    for k in range(1, args.shards + 1):
        files = [p for p in find(args.results, 'shard.jsonl') if p.parent.name == f'shard-{k}']
        if not files:
            problems.append(f'shard {k} uploaded no results')
            continue
        count = 0
        for ev in load_jsonl(files[0]):
            if ev.get('type') != 'test' or ev.get('event') == 'started':
                continue
            name = ev['name']
            event = ev['event']
            count += 1
            if name in seen:
                problems.append(f'test ran twice: {name} in shards {seen[name]} and {k}')
            seen[name] = k
            if event in ('failed', 'timeout'):
                failed.append(name)
            elif event == 'ignored':
                ignored_events.append(name)
        print(f'shard {k}: {count} test results')

    if expected:
        runnable = {n for n, ig in expected.items() if not ig}
        ignored_listed = sorted(n for n, ig in expected.items() if ig)
        missing = sorted(runnable - set(seen))
        extra = sorted(set(seen) - set(expected))
        if missing:
            problems.append(f'{len(missing)} tests in the archive did not run, e.g. {missing[:5]}')
        if extra:
            problems.append(f'{len(extra)} results are not in the archive list, e.g. {extra[:5]}')
        print(f'archive tests: {len(expected)}; ignored: {len(ignored_listed)}; results: {len(seen)}')
        if ignored_listed:
            print('ignored tests (same as cargo test): ' + ', '.join(ignored_listed[:20]))

    if failed:
        problems.append(f'{len(failed)} tests failed: {failed[:20]}')
    if ignored_events:
        problems.append(f'{len(ignored_events)} tests were ignored: {ignored_events[:10]}')

    harness = find(args.results, 'harness-results.json')
    if not harness:
        problems.append('missing harness = false results from the build job')
    else:
        data = json.loads(harness[0].read_bytes().decode('utf-8-sig'))
        runs = data.get('runs', data)
        if isinstance(runs, dict):
            runs = [runs]
        names = {(r.get('package'), r.get('test')) for r in runs}
        required_harness = {
            ('studio-ui', 'windows'),
            ('desktop-studio', 'linux_studio_window'),
            ('path-tracer', 'render_session_backend_switch'),
        }
        if names != required_harness:
            problems.append(f'harness = false results are {sorted(names)}, expected {sorted(required_harness)}')
        for r in runs:
            print(f"harness {r.get('package')}::{r.get('test')}: exit={r.get('exit')}")
            if r.get('exit') != 0:
                problems.append(f"harness = false test {r.get('package')}::{r.get('test')} exited {r.get('exit')}")

    if 'ignored_listed' not in locals():
        ignored_listed = []

    if inventories:
        inv = json.loads(inventories[0].read_bytes().decode('utf-8-sig'))
        for suite in inv['suites']:
            prefix = suite['binary_id'] + '$'
            passed = sum(1 for n in seen if n.startswith(prefix))
            ignored_native = [n for n in ignored_listed if n.startswith(prefix)]
            status = 'ok' if passed >= suite['minimum'] and not ignored_native else 'SHORT'
            print(f"native suite {suite['binary_id']}: ran={passed}, minimum={suite['minimum']}, ignored={len(ignored_native)} {status}")
            if passed < suite['minimum']:
                problems.append(f"native suite {suite['binary_id']} ran {passed}, minimum {suite['minimum']}")
            if ignored_native:
                problems.append(f"native suite {suite['binary_id']} ignored {ignored_native[:5]}")

    if problems:
        for p in problems:
            print(f'::error::{p}')
        return 1
    print('Windows full suite: all shards, doctests and native suites passed')
    return 0


if __name__ == '__main__':
    sys.exit(main())
