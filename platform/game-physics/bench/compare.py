"""Runs engines on the scenes, judges all with the same judge, and prints a table for a document.

    compare.py <folder> <rounds> <scene,scene,…> <threads,threads,…> <engine> …

<folder> has `bin/` with parity_bench (the judge) and, whichever are asked for, parity_bodies (ours),
box3d_bench, jolt_bench and parity_rapier (parity_bench of the last version on Rapier, see README.md), and `scenes/` as `parity_bench dump` writes them. A round
takes each engine once, every second one in the reverse order. Each number is the middle of the rounds,
with the best of them in brackets, and the worst step is the best of them: what the machine did meanwhile is
in the others. An engine
`ours:name` is `bin/parity_bodies-name`, for before and after, and with `+alone` after it single bodies may
rest in a heap that moves.

All runs are added to `runs.jsonl` in the folder. With 0 rounds nothing runs, and the table is made of
those, so that a long series can be measured in pieces.
"""

import hashlib
import json
import os
import statistics
import subprocess
import sys

FOLDER = os.path.abspath(sys.argv[1])
ROUNDS = int(sys.argv[2])
SCENES = sys.argv[3].split(",")
THREADS = sys.argv[4].split(",")
ENGINES = sys.argv[5:]


def program(name):
    return os.path.join(FOLDER, "bin", name)


def command(engine, scene, threads, poses):
    file = os.path.join(FOLDER, "scenes", scene + ".scene")
    # Names for the scenes that the harness builds itself, a file for others.
    name = file if scene.startswith("pile") else scene
    if engine == "rapier":
        return [program("parity_rapier"), "run", name, threads, "0", poses]
    if engine == "jolt":
        return [program("jolt_bench"), file, threads, "10", "2", "0.02", poses]
    if engine == "box3d":
        return [program("box3d_bench"), file, threads, "4", poses]
    alone = ["alone"] if engine.endswith("+alone") else []
    ours = "parity_bodies" + engine[4:].removesuffix("+alone").replace(":", "-")
    return [program(ours), name, threads, "4", poses, *alone]


def values(text):
    return dict(word.split("=", 1) for word in text.split() if "=" in word)


def run(engine, scene, threads):
    poses = os.path.join(FOLDER, "poses-" + engine.replace(":", "-"))
    done = subprocess.run(command(engine, scene, threads, poses), capture_output=True, text=True)
    if done.returncode != 0:
        print(engine, scene, done.stderr.strip()[-300:], file=sys.stderr)
        return None
    lines = done.stdout.strip().splitlines()
    result = values(lines[-1])
    result["more"] = lines[:-1]
    with open(poses, "rb") as file:
        result["hash"] = hashlib.sha256(file.read()).hexdigest()[:10]
    name = command("rapier", scene, "1", poses)[2]
    judge = subprocess.run([program("parity_bench"), "judge", name, poses], capture_output=True, text=True)
    result.update(values(judge.stdout))
    os.remove(poses)
    return result


def main():
    head = "| Scene | Threads | Engine | median | p99 | worst | mean ms | overlap most / end mm | joint mm | drift mm | escaped | MB |"
    print(head)
    print("|" + " --- |" * (head.count("|") - 1))
    for scene in SCENES:
        for threads in THREADS:
            results = {engine: [] for engine in ENGINES}
            if ROUNDS == 0:
                with open(os.path.join(FOLDER, "runs.jsonl")) as file:
                    for one in map(json.loads, file):
                        if (one["scene"], one["threads"]) == (scene, threads) and one["engine"] in results:
                            results[one["engine"]].append(one)
            for turn in range(ROUNDS):
                for engine in ENGINES if turn % 2 == 0 else ENGINES[::-1]:
                    result = run(engine, scene, threads)
                    if result:
                        results[engine].append(result)
                        with open(os.path.join(FOLDER, "runs.jsonl"), "a") as file:
                            file.write(json.dumps({**result, "scene": scene, "threads": threads, "engine": engine}) + "\n")
            for engine, runs in results.items():
                if not runs:
                    print(f"| {scene} | {threads} | {engine} | – |")
                    continue
                middle = lambda key: statistics.median(float(r.get(key, "nan")) for r in runs)
                worst = min(float(r.get("worst_ms", "nan")) for r in runs)
                both = lambda key: f"{middle(key):.2f} ({min(float(r[key]) for r in runs):.2f})"
                mm = lambda key: f"{1000 * middle(key):.1f}"
                same = "" if len({r["hash"] for r in runs}) == 1 else " (differs between runs!)"
                steps = runs[0]["steps"].split("/")
                short = "" if steps[0] == steps[1] else f" ({steps[0]} of {steps[1]} steps)"
                print(
                    f"| {scene} | {threads} | {engine}{same}{short} | {both('median_ms')} | {both('p99_ms')}"
                    f" | {worst:.2f} | {both('mean_ms')} | {mm('pen_max_m')} / {mm('pen_end_m')}"
                    f" | {mm('joint_err_m')} | {mm('drift_m')} | {runs[0].get('escaped')} | {middle('mem_mb'):.0f} |",
                    flush=True,
                )
                for line in runs[-1]["more"] if ROUNDS else []:
                    print(f"  {engine}: {line}", file=sys.stderr)


main()
