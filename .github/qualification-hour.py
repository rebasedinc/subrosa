"""Run one Arm64 soak and verify its recorded comparisons."""
import datetime
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import time

HOUR = 3600

def utc():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()

def save(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")

def soak(out, seed):
    if platform.machine() != "aarch64" or seed not in (1, 2, 3, 4):
        raise ValueError("The soak requires Arm64 and a seed from 1 through 4.")
    state = out / "state"
    os.environ["XDG_STATE_HOME"] = str(state)
    invocation = time.time()
    subprocess.run(["timeout", "--kill-after=3", "84m", "cargo", "xtask", "soak",
                    "--project", "semver", "--seed", str(seed), "--hours", "1"], check=True)
    return verify(out, seed, invocation, time.time())

def verify(out, seed, invocation, finished):
    record, = (out / "state").glob("subrosa/qualification/soak-*/*/steps.jsonl")
    rows = [json.loads(line) for line in record.read_text().splitlines() if line]
    first, end = rows[0], rows[-1]
    if (first["type"] != "run" or first["seed"] != seed or first["project"] != "semver"
            or first["host"] != "linux aarch64" or not first["digest"] or end["type"] != "end"):
        raise ValueError("The soak record does not identify a complete run of the requested seed.")
    steps = rows[1:-1]
    if not steps or any(r["type"] != "step" or r["step"] != i for i, r in enumerate(steps)):
        raise ValueError("The soak record has missing or unordered steps.")
    disk = end["store"]
    if end["steps"] != len(steps) or disk["physical"] > disk["size"] + disk["size"] // 20:
        raise ValueError("The final soak record has the wrong step count or exceeds the store budget.")
    start = datetime.datetime.fromisoformat(first["time"].replace("Z", "+00:00"))
    if start.tzinfo is None:
        start = start.replace(tzinfo=datetime.timezone.utc)
    elapsed = finished - start.timestamp()
    if start.timestamp() < invocation - 1 or elapsed < HOUR - 1:
        raise ValueError("The soak record predates this invocation or covers less than one hour.")
    comparisons = sum(isinstance(row["compared"], str) and bool(row["compared"]) for row in steps)
    if not comparisons:
        raise ValueError("The soak recorded no comparison with a clean run.")
    finish = datetime.datetime.fromtimestamp(finished, datetime.timezone.utc)
    return dict(test_started=start.isoformat(), finished_after_sweep=finish.isoformat(), seconds_through_sweep=elapsed,
                configured_seconds=HOUR, steps=len(steps), seed=seed, project=first["project"],
                comparisons=comparisons, product_digest=first["digest"],
                file=str(record.relative_to(out)), sha256=hashlib.sha256(record.read_bytes()).hexdigest())

def main():
    role, sha, place = sys.argv[1:]
    out = Path(place)
    observed = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    if observed != sha:
        raise ValueError(f"Expected product commit {sha}, found {observed}.")
    # The boot ID distinguishes ephemeral hosts even when they use the same image.
    info = dict(source=sha, role=role, boot_id=Path("/proc/sys/kernel/random/boot_id").read_text().strip(),
                arch=platform.machine(), run=os.environ["GITHUB_RUN_ID"], runner=os.environ["RUNNER_NAME"],
                setup_started=utc(), cpu=os.cpu_count())
    save(out / "host.json", info)
    result = soak(out, int(role.removeprefix("soak-")))
    save(out / "result.json", {**info, **result, "completed":utc()})

if __name__ == "__main__":
    main()
