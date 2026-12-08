"""Collect one native qualification on its own runner."""
import datetime
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import time
import tomllib

HOUR = 3600

def utc():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()

def save(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")

def lines(path):
    return [json.loads(line) for line in path.read_text().splitlines() if line]

def command(args, budget):
    print(utc(), *map(str, args), flush=True)
    subprocess.run(["timeout", "--kill-after=3", f"{max(1, int(budget))}s", *args], check=True)

def fuzz(out):
    with Path("fuzz/Cargo.toml").open("rb") as manifest:
        targets = [item["name"] for item in tomllib.load(manifest)["bin"]]
    assert len(set(targets)) == len(targets) == 40
    report = Path("target/fuzz/fuzz-0.jsonl")
    try:
        command(["cargo", "xtask", "fuzz", "--all", "--runs", "1", "--seed", "1"], 39*60)
    finally:
        if report.is_file():
            shutil.copyfile(report, out / "build-check.jsonl")
    preflight = [row for row in lines(report) if row.get("type") == "test"]
    assert {row["crate"] for row in preflight} == set(targets)
    assert all(row["status"] == "exit 0" and not row["found"] for row in preflight)
    start, wall = time.monotonic(), utc()
    end = start + HOUR
    results = {}
    for index, target in enumerate(targets):
        left = end - time.monotonic()
        count = len(targets) - index
        seconds = int(left/count) - 6
        if seconds < 1:
            raise RuntimeError(f"The test hour expired before {target}.")
        report.unlink(missing_ok=True)
        began = utc()
        try:
            command(["cargo", "xtask", "fuzz", target, "--seconds", str(seconds)], left - 3)
        finally:
            if report.is_file():
                shutil.copyfile(report, out / (target + ".jsonl"))
        row, = [r for r in lines(report) if r.get("type") == "test"]
        assert row["crate"] == target and row["status"] == "exit 0" and not row["found"], target
        counters = row["counters"]
        assert counters["runs"] > 0 and counters["seed"] > 0
        results[target] = dict(requested_seconds=seconds, started=began, finished=utc(), **counters)
        save(out / "targets.json", results)
    duration = time.monotonic() - start
    # Each target must finish and flush its counters before the wall deadline.
    assert HOUR - 10 <= duration <= HOUR
    return dict(test_started=wall, test_finished=utc(), seconds=duration, targets=results,
                executions=sum(row["runs"] for row in results.values()))

def soak(out, seed):
    assert platform.machine() == "aarch64" and seed in (1, 2, 3, 4)
    state = out / "state"
    os.environ["XDG_STATE_HOME"] = str(state)
    invocation = time.time()
    command(["cargo", "xtask", "soak", "--project", "semver", "--seed", str(seed), "--hours", "1"], 84*60)
    record, = state.glob("subrosa/qualification/soak-*/*/steps.jsonl")
    rows = lines(record)
    first, end = rows[0], rows[-1]
    assert first["type"] == "run" and first["seed"] == seed and first["project"] == "semver"
    assert first["host"] == "linux aarch64" and first["digest"] and end["type"] == "end"
    steps = rows[1:-1]
    assert steps and all(r["type"] == "step" and r["step"] == i for i, r in enumerate(steps))
    disk = end["store"]
    assert end["steps"] == len(steps) and disk["physical"] <= disk["size"] + disk["size"]//20
    start = datetime.datetime.fromisoformat(first["time"].replace("Z","+00:00"))
    if start.tzinfo is None:
        start = start.replace(tzinfo=datetime.timezone.utc)
    elapsed = time.time() - start.timestamp()
    assert start.timestamp() >= invocation-1 and elapsed >= HOUR-1
    return dict(test_started=start.isoformat(), finished_after_sweep=utc(), seconds_through_sweep=elapsed,
                configured_seconds=HOUR, steps=len(steps), seed=seed, project=first["project"],
                comparisons=sum(r["compared"] is not None for r in steps), product_digest=first["digest"],
                file=str(record.relative_to(out)), sha256=hashlib.sha256(record.read_bytes()).hexdigest())

def main():
    role, sha, place = sys.argv[1:]
    out = Path(place)
    observed = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    assert observed == sha
    # The boot ID distinguishes ephemeral hosts even when they use the same image.
    info = dict(source=sha, role=role, boot_id=Path("/proc/sys/kernel/random/boot_id").read_text().strip(),
                arch=platform.machine(), run=os.environ["GITHUB_RUN_ID"], runner=os.environ["RUNNER_NAME"],
                setup_started=utc(), cpu=os.cpu_count())
    save(out / "host.json", info)
    if role == "fuzz":
        assert platform.machine() == "x86_64"
        result = fuzz(out)
    else:
        result = soak(out, int(role.removeprefix("soak-")))
    save(out / "result.json", {**info, **result, "completed":utc()})

if __name__ == "__main__":
    main()
