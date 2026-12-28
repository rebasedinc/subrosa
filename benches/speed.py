"""Compare a candidate with the last release and with Cargo on this machine: the time, the CPU time, the memory and the disk space.

The lab of `benchmark.py` prepares the pinned projects, samples each command and checks its output. Each tool takes each step after
the same edits. A step that the candidate slows down in two runs stops the release.
"""
import importlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from collections import Counter, defaultdict
from datetime import datetime, timezone
from itertools import count
from pathlib import Path
from statistics import median

import benchmark as lab
from project_worker import execute

native = importlib.import_module("benchmark-host")

TOOLS = ("cargo", "previous", "current")
# Release 0.3.0 runs no Clippy in the check of tokio, whose manifest declares Clippy lints.
STEPS = {"ripgrep": "build,warm-build,tree-2,tree-edit,tree-5,warm-check,warm-test", "tokio": "build,warm-build,tree-2,tree-edit"}
WORKFLOWS = {"build": "cold build", "warm-build": "unchanged build", "tree-2": "second worktree", "tree-edit": "one edit",
             "tree-5": "five worktrees at once", "warm-check": "unchanged check", "warm-test": "repeated test"}
# One run. A step without a change is short, so it repeats in each round.
ROUNDS, REPEATS = 3, 5
MINUTES = 30
METRICS = {"time": ("wall_ns", 1e6, "ms"), "cpu": ("cpu_ns", 1e6, "ms"), "memory": ("peak_bytes", 2**20, "MiB"),
           "disk": ("retained_bytes", 2**20, "MiB"), "work": ("work", 1, "")}
# What the candidate can need, as a share of what the last release needs. The counters add up to 9 ms to the time of a command
# on Linux, and the CPU time of Windows has steps of 15.6 ms. The work is an exact count.
LIMITS = {"time" if os.name == "nt" else "cpu": 1.1, "disk": 1.1, "work": 1}
# The first two releases with this check only get a warning. Each of them follows one of these.
WARNED = ("0.3.0", "0.4.0")
# Each command comes from another terminal, because a saved result must not depend on one.
TERMINAL = ("SHLVL", "SSH_CONNECTION", "TERM_SESSION_ID", "WT_SESSION")
NONCES = count(1)


class Project(lab.Project):
    def apply_reviews(self, tree):
        """Do the part of a person: release 0.3.0 turns each exception with no date off, and `sr export` waits for a review."""
        manifest = tree / "subrosa.toml"
        text = re.sub(r"imported from [\w./-]+\. Review before use", "reviewed", manifest.read_text(encoding="utf-8"))
        manifest.write_text(text.replace("expires = 1970-01-01", "expires = 2099-12-31"), encoding="utf-8", newline="\n")


def prepare(temp, out, programs, names):
    """Give each `sr` its own import, store and machine service, because two versions can differ in each format."""
    hosts = {tool: lab.Host(os.environ["XTASK"], out / tool, MINUTES) for tool in programs}
    projects = defaultdict(dict)
    for tool, host in hosts.items():
        host.sr, host.temp = programs[tool], temp
        host.env["SUBROSA_ADMISSION"] = str(temp / ("a" + tool[0]))
        for name in names:
            plan, = json.loads(host.run([host.xtask, "lab", "run", name, STEPS[name], native.machine(), "--plan"]))["hosts"]
            machine = native.preflight(host, plan)
            lab.save(host.out / "host-run.json", machine)
            work = temp / (tool[0] + name[0])
            work.mkdir()
            project = projects[name][tool] = Project(host, *plan["projects"], work)
            project.libraries = {}
            project.prepare()
    return projects, machine


def work(cost, log):
    """The units that a command compiled and the tests that it ran."""
    events = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines() if line.startswith("{")]
    return len(cost["rebuilt"][0]) + sum(
        event.get("type") == "case" and event["outcome"] != "filtered" and not event["reused"] for event in events)


def sequence(arms, steps, turn, samples, tools):
    """Take the steps with each tool in new checkouts. The first tool changes, and each one must give the same output."""
    with tempfile.TemporaryDirectory(dir=arms["current"].work, ignore_cleanup_errors=True) as folder:
        for step in steps:
            name = step["comparison"]
            for repeat in range(REPEATS if name.startswith("warm-") else 1):
                nonce, first, outputs = next(NONCES), (turn + repeat) % len(tools), []
                for tool in tools[first:] + tools[:first]:
                    arm, project = ("cargo", arms["current"]) if tool == "cargo" else ("sr", arms[tool])
                    group, logs, row = Path(folder) / tool, Path(folder) / str(nonce) / tool, {"nonce": nonce}
                    project.host.env.update(dict.fromkeys(TERMINAL, str(nonce)))
                    if (probe := group / arm / f"probe-{name}-0").exists():
                        lab.discard(probe)
                    outputs.append(project.run_arm(arm, step, logs, group, row))
                    if not step["score"]:
                        continue
                    cost = row[arm]
                    # Five builds at once share their work in an order of their own.
                    if tool != "cargo" and name != "tree-5":
                        cost["work"] = work(cost, logs / arm / "0.stdout")
                    for metric, (key, *_) in METRICS.items():
                        if key in cost:
                            samples[project.p["project"], WORKFLOWS[name], metric][tool].append(cost[key])
                lab.require(outputs.count(outputs[0]) == len(tools), f"The tools give different outputs for {name}: {str(outputs)[:3000]}")


def run(projects, slow):
    """One run of each sequence. After the first run, `slow` selects the sequences, and Cargo does not run again."""
    samples = defaultdict(lambda: defaultdict(list))
    for name, arms in projects.items():
        sequences = defaultdict(list)
        for step in arms["current"].p["steps"]:
            first, *_ = *step["prerequisites"], step["comparison"]
            sequences[first].append(step)
        for steps in sequences.values():
            if not slow or {(name, WORKFLOWS.get(step["comparison"])) for step in steps} & {row[:2] for row in slow}:
                for turn in range(ROUNDS):
                    sequence(arms, steps, turn, samples, TOOLS[1:] if slow else TOOLS)
    return samples


def repeated(measure):
    """The rows that are slow in two of at most three runs. `measure` takes the slow rows and gives the samples of one run,
    or none when the time ends."""
    slow = Counter()
    for _ in range(3):
        found = measure(slow)
        slow.update(row for row, tools in found.items()
                    if row[-1] in LIMITS and median(tools["current"]) > LIMITS[row[-1]] * median(tools["previous"]))
        if not found or not slow or max(slow.values()) > 1:
            break
    return [row for row, runs in slow.items() if runs > 1]


def main(previous, *names):
    if "SR" not in os.environ:
        sys.exit("Give the candidate with --sr PATH")
    if not STEPS.keys() >= set(names):
        sys.exit(f"Select {' or '.join(STEPS)}")
    base = lab.ROOT / "benchmark_results"
    base.mkdir(exist_ok=True)
    out = Path(tempfile.mkdtemp(prefix="speed_", dir=base))
    # On Windows, Rust gives a path with a prefix that no user types. Both programs start from a plain path.
    programs = {"previous": Path(previous.removesuffix(lab.EXE) + lab.EXE).resolve(strict=True),
                "current": Path(os.environ["SR"].removeprefix("\\\\?\\"))}
    last = execute([programs["previous"], "--version"]).split()[1]
    samples, once = defaultdict(lambda: defaultdict(list)), []
    date = datetime.now(timezone.utc).isoformat(timespec="seconds")

    def measure(slow):
        try:
            found = run(projects, slow)
        except (TimeoutError, subprocess.TimeoutExpired):
            if not slow or time.monotonic() < next(iter(projects.values()))["previous"].host.deadline:
                raise
            once.extend(slow)
            return {}
        for row, tools in found.items():
            for tool, values in tools.items():
                samples[row][tool] += values
        return found

    def line(row):
        _, scale, unit = METRICS[row[-1]]
        values = [f"{tool} {median(samples[row][key]) / scale:,.1f} {unit}".strip()
                  for tool, key in (("sr", "current"), (last, "previous"), ("Cargo", "cargo"))
                  if None not in samples[row].get(key, [None])]
        return f"{', '.join(row)}: {', '.join(values)}"

    # The service of each `sr` can still hold a file, and Windows then keeps the directory. A socket of Unix needs a short path.
    with native.exclusive(), tempfile.TemporaryDirectory(
        prefix="sr-", dir=lab.ROOT.anchor if os.name == "nt" else "/var/tmp", ignore_cleanup_errors=True
    ) as temp:
        projects, machine = prepare(Path(temp), out, programs, names or STEPS)
        slow = repeated(measure)
    slower = [*map(line, slow), *(f"{line(row)}, in one run before the time ended" for row in once)]
    lab.save(out / "speed.json", {
        "revision": execute(["git", "rev-parse", "HEAD"]), "date": date, "platform": native.machine(), "host": machine, "slower": slower,
        "rows": [dict(zip(("project", "workflow", "metric"), row)) | tools for row, tools in samples.items()]})
    print("\n".join(map(line, samples)))
    if slower:
        text = "\n".join([f"The candidate is slower than {last}:", *slower])
        if slow and last not in WARNED:
            sys.exit(text)
        print(f"Warning. {text}")


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
