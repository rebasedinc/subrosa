"""Use the pinned resolver and compatibility harnesses on separate native Linux machines."""
import argparse
import csv
import datetime
import gzip
import hashlib
import json
import os
import platform
import shutil
import subprocess
import tempfile
import time
from pathlib import Path


def run(args):
    source = Path.cwd()
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=False)
    root = Path(tempfile.mkdtemp(prefix="sr-cohort-", dir=source.parent))
    tree = root / "candidate"
    available = 60 * args.minutes
    if args.expires_at:
        available = min(available, args.expires_at - time.time() - 300)
    timeout = time.monotonic() + available
    index_sha = "fe6b83c18e59e99352af20e4160fd7779fb577f7"
    env = os.environ.copy()
    # The uploaded worktree identifies the driver. Each measured checkout has its own Git revision.
    for inherited in ("DM_SOURCE_REVISION", "DM_SOURCE_STATE", "RUSTC_WRAPPER", "CARGO_TARGET_DIR"):
        env.pop(inherited, None)

    def device_writes():
        device = os.stat(root).st_dev
        counters = Path(f"/sys/dev/block/{os.major(device)}:{os.minor(device)}/stat")
        return int(counters.read_text().split()[6]) * 512

    def step(label, argv, cwd=source, limit=None, metrics=False, extra=None):
        seconds = min(limit or 2**31, int(timeout-time.monotonic()))
        if seconds < 20:
            raise RuntimeError("The machine reached the measurement deadline")
        argv = list(map(str, argv))
        wrapped = ["/usr/bin/time","-v","-o",str(out/(label+".resources")),*argv] if metrics else argv
        wrapped = ["timeout","-k","10s",str(seconds-15)+"s",*wrapped]
        started = time.monotonic()
        written = device_writes() if metrics else None
        free = shutil.disk_usage(root).free
        print(label, flush=True)
        with (out / (label + ".log")).open("w") as log:
            proc = subprocess.run(wrapped, cwd=cwd, env={**env, **(extra or {})}, stdout=log, stderr=subprocess.STDOUT,
                                  timeout=seconds)
        with (out / "steps.jsonl").open("a") as log:
            log.write(json.dumps({"step": label, "command":argv, "exit": proc.returncode,
                                  "wall_seconds":round(time.monotonic()-started,3),
                                  "host_device_writes_bytes":device_writes()-written if metrics else None,
                                  "host_allocated_delta_bytes":free-shutil.disk_usage(root).free,
                                  "finished": datetime.datetime.now(datetime.timezone.utc).isoformat()}) + "\n")
        if proc.returncode:
            raise RuntimeError(f"{label} exited {proc.returncode}")

    step("checkout-local", ["git", "clone", "--no-checkout", "--local", source, tree])
    step("checkout-revision", ["git", "checkout", "--detach", args.sha], tree)
    assert subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=tree, text=True).strip() == args.sha
    assert not subprocess.check_output(["git", "status", "--porcelain"], cwd=tree)
    step("host", ["cargo", "xtask", "bench", "host"], tree)
    step("compiler", ["rustc", "-vV"], tree)
    step("cpu", ["lscpu"], tree)
    step("disks", ["lsblk", "-o", "NAME,TYPE,SIZE,FSTYPE,MOUNTPOINTS"], tree)
    (out / "inputs.json").write_text(json.dumps({"source": args.sha, "host": platform.platform(),
        "arch": platform.machine(), "workload": args.group, "scratch": str(root),
        "workers": 16, "budget_minutes": args.minutes}, indent=2) + "\n")
    if args.group == "compat":
        work = root / "compare"
        work.mkdir()
        results = out / "results.jsonl"
        results.touch(exist_ok=False)
        (work / "results.jsonl").symlink_to(results)
        shutil.copy2(tree / "benches/compat/crates.txt", out / "selected.txt")
        try:
            step("top-1000", ["cargo", "xtask", "compat", "run", "--count", "1000", "--jobs", "16", "--work", work], tree, metrics=True)
        finally:
            for path in work.glob("*.md"):
                shutil.copy2(path, out / path.name)
        rows = [json.loads(line) for line in results.read_text().splitlines()]
        assert len(rows) == 1000 == len({(x["name"],x["version"]) for x in rows})
        return

    index = root / "index"
    step("new-index", ["git", "init", "--quiet", index])
    step("fetch-index", ["git", "-c", "protocol.version=2", "fetch", "--depth=1",
                         "https://github.com/rust-lang/crates.io-index", index_sha], index)
    step("checkout-index", ["git", "checkout", "--quiet", "--detach", index_sha], index)
    assert subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=index, text=True).strip() == index_sha
    selection = out / "selected.txt"
    with gzip.open(tree / "benchmarks/resolution/per-crate.csv.gz", "rt", newline="") as data, selection.open("w") as dest:
        table = csv.reader(data)
        next(table)
        rows = [(row[0],row[1]) for row in table]
        assert len(rows) == 391462 == len(set(rows))
        for name, version in rows:
            dest.write(f"{name} {version}\n")
    (out / "selection.sha256").write_text(hashlib.sha256(selection.read_bytes()).hexdigest() + "\n")
    step("comparison-tool", ["cargo", "build", "--locked", "--release", "--manifest-path", "tools/resolve-compare/Cargo.toml"], tree)
    tool = tree / "tools/resolve-compare/target/release/resolve-compare"
    step("registry", ["timeout", "-k", "15s", "86m", tool, "campaign", index, out, "--threads", "16",
                      "--roots", selection, "--bound", "10", "--minutes", "72"], tree, metrics=True)
    assert (out / "summary.txt").is_file()
    with (out / "roots.jsonl").open() as records:
        assert sum(bool(line.strip()) for line in records) == len(rows)
    for name in ["uv", "zed", "iggy"]:
        step("cargo-"+name, [tree/".github/run-with-memory", "taskset", "-c", "2-7", "cargo", "xtask", "bench", "cargo", "--trials", "1", "--project", name],
             tree, metrics=True, extra={"SUBROSA_BENCH_BASELINES":str(out/"cargo-large"/name)})



if __name__ == "__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("group",choices=["compat","resolve"])
    parser.add_argument("--sha",required=True)
    parser.add_argument("--minutes",required=True,type=int)
    parser.add_argument("--out",required=True)
    parser.add_argument("--expires-at",type=int,default=0)
    run(parser.parse_args())
