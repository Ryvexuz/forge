"""Aggregate the sharded Windows suite into one pass/fail result.

Checks that every shard reported, that no test failed, that no test was ignored
(the old single run required zero ignored), that the shards together ran every
test in the archive exactly once, and that each required native suite reached
its minimum passed count.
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
            bid = suite['binary-id']
            for case, info in suite['testcases'].items():
                expected[f'{bid}${case}'] = bool(info.get('ignored'))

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
        missing = sorted(set(expected) - set(seen))
        extra = sorted(set(seen) - set(expected))
        if missing:
            problems.append(f'{len(missing)} tests in the archive did not run, e.g. {missing[:5]}')
        if extra:
            problems.append(f'{len(extra)} results are not in the archive list, e.g. {extra[:5]}')
        ignored_listed = sorted(n for n, ig in expected.items() if ig)
        if ignored_listed:
            problems.append(f'{len(ignored_listed)} tests are ignored, e.g. {ignored_listed[:5]}')
        print(f'archive tests: {len(expected)}; results: {len(seen)}')

    if failed:
        problems.append(f'{len(failed)} tests failed: {failed[:20]}')
    if ignored_events:
        problems.append(f'{len(ignored_events)} tests were ignored: {ignored_events[:10]}')

    if inventories:
        inv = json.loads(inventories[0].read_bytes().decode('utf-8-sig'))
        for suite in inv['suites']:
            prefix = suite['binary_id'] + '$'
            passed = sum(1 for n in seen if n.startswith(prefix))
            status = 'ok' if passed >= suite['minimum'] else 'SHORT'
            print(f"native suite {suite['binary_id']}: ran={passed}, minimum={suite['minimum']} {status}")
            if passed < suite['minimum']:
                problems.append(f"native suite {suite['binary_id']} ran {passed}, minimum {suite['minimum']}")

    if problems:
        for p in problems:
            print(f'::error::{p}')
        return 1
    print('Windows full suite: all shards, doctests and native suites passed')
    return 0


if __name__ == '__main__':
    sys.exit(main())
