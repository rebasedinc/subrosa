"""One first test on untouched Cargo files. The signing Mac keeps the command logs and the candidate receipt."""
import importlib
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from benchmark import Host, ROOT, read, require, save
from project_worker import cargo_tests, records, sr_tests

native = importlib.import_module("benchmark-host")
WORKFLOWS = {"first": "first test before import", "repeat": "repeat before import", "verify": "verify before import"}
METRICS = {"time": "wall_ns", "cpu": "cpu_ns", "memory": "peak_bytes", "disk": "retained_bytes"}


def evidence(revision):
    return Path.home() / ".local/state/subrosa/qualification/first-test" / revision


def inspect_tree(host, tree, folder, *, first):
    """Allow trial outputs only under target. Record other writes and reject changes to tracked inputs."""
    status = host.run(["git", "status", "--porcelain", "--ignored", "--untracked-files=all",
                       "--", ".", ":(exclude)target"], tree)
    (folder / "changes.txt").write_text(status, encoding="utf-8")
    require((tree / "Cargo.lock").is_file(), "Missing upstream Cargo.lock")
    require(not first or not (tree / "target").exists() and not status, "Prepared Cargo checkout")
    require(not any(p.name in ("subrosa.toml", "subrosa.lock") for p in tree.rglob("subrosa.*")
                    if p.relative_to(tree).parts[0] != "target"), "Native files outside target")
    host.run(["git", "diff", "--exit-code", "HEAD"], tree)
    files = [path for name in ("Cargo.toml", "Cargo.lock") for path in tree.rglob(name)
             if path.relative_to(tree).parts[0] != "target"]
    return host.inventory(tree, files)


def sample(host, name, tree, home, command, env, original):
    folder = host.out / name
    folder.mkdir()
    limit = min(900, int(host.deadline - time.monotonic()) - 10)
    require(limit > 0, "First test budget exhausted")
    # Cargo prints harness boundaries on stderr and cases on stdout. Keep their order through exec.
    shell = 'exec "$@" 2>&1' if name == "cargo" else 'exec "$@"'
    paths = [tree / "target", home]
    host.run([host.xtask, "lab", "sample", folder, limit, "on", *paths, "--", tree, "--",
              "/bin/sh", "-c", shell, "trial", *command], seconds=limit + 10, extra=env)
    cost = read(folder / "measurement.json")
    require(cost["status"] == ["ok"], f"{name} failed. See {folder}")
    cost.update(read(folder / "allocation.json"), command=list(map(str, command)), retained_bytes=host.footprint(paths))
    require(inspect_tree(host, tree, folder, first=False) == original, f"{name} changed Cargo files")
    save(folder / "cost.json", cost)
    return (folder / "0.stdout").read_text(encoding="utf-8")


def compare(text, expected, stage):
    cases, replaced = sr_tests(text)
    require(not replaced and cases == expected, f"{stage} changed test identities or outcomes")
    totals = next(event for event in records(text) if event["type"] == "tests")
    require(totals["failed"] == 0 and totals["passed"] > 0 and totals["filtered"] == 0, "Incomplete locked tests")
    if stage == "first":
        require(totals["reused"] == 0, "First run reused a test")
    if stage == "repeat":
        require(totals["reused"] > 0, "Repeat reused no passes")
    if stage == "verify":
        require(totals["verified"] == totals["matched"] == totals["candidates"] > 0
                and totals["unconfirmed"] == totals["differed"] == 0,
                "No verified passes or verification incomplete")


def rows(folder):
    """Recheck every saved command before reducing the readings. Missing counters stay absent."""
    costs = {}
    expected = cargo_tests((folder / "cargo/0.stdout").read_text(encoding="utf-8"), set())
    for name in ("cargo", *WORKFLOWS):
        if name != "cargo":
            compare((folder / name / "0.stdout").read_text(encoding="utf-8"), expected, name)
        cost = read(folder / name / "cost.json")
        measurement = read(folder / name / "measurement.json")
        require(cost["status"] == ["ok"] and cost["wall_ns"] > 0 and all(cost[k] == v for k, v in measurement.items()),
                f"Invalid {name} measurement")
        costs[name] = cost
    result = []
    for name, workflow in WORKFLOWS.items():
        for metric, key in METRICS.items():
            row = {"project": "ripgrep", "workflow": workflow, "metric": metric}
            for tool, stage in [("current", name), ("cargo", "cargo")]:
                if tool == "cargo" and name != "first":
                    continue
                value = costs[stage][key]
                if value is not None:
                    require(type(value) is int and value >= 0, f"Invalid {stage} {metric}")
                    row[tool] = [value]
            if "current" in row or "cargo" in row:
                result.append(row)
    return result


def trial(host, url, pin, compiler, binary):
    cargo = Path(host.run(["rustup", "which", "--toolchain", compiler, "cargo"]).strip())
    sysroot = cargo.parents[1]
    host.env.update(PATH=str(cargo.parent) + os.pathsep + host.env["PATH"], SUBROSA_ADMISSION=str(host.temp / "a"))
    trees = [host.temp / name for name in ("sr", "cargo")]
    cache = Path(os.getenv("SUBROSA_BENCH_DIR", Path.home() / ".cache/subrosa-bench")) / "ripgrep"
    source = cache if (cache / ".git").exists() and host.run(
        ["git", "rev-parse", f"--disambiguate={pin}"], cache).strip() == pin else url
    for tree in trees:
        host.run(["git", "init", "-q", tree])
        host.run(["git", "fetch", "--quiet", "--depth=1", source, pin], tree, seconds=180)
        host.run(["git", "checkout", "--quiet", "--detach", pin], tree)
        source = tree
    sr_tree, cargo_tree = trees
    inputs = []
    for tree in trees:
        folder = host.out / ("inputs-" + tree.name)
        folder.mkdir()
        inputs.append(inspect_tree(host, tree, folder, first=True))
    require(inputs[0] == inputs[1], "Different upstream Cargo files")
    save(host.out / "inputs.json", {"revision": pin, "files": inputs[0], "compiler": compiler, "jobs": host.jobs})
    ours, theirs = host.temp / "native-home", host.temp / "cargo-home"
    ours.mkdir()
    theirs.mkdir()
    sr = [binary, "--set", f"store={ours / 'store'}", "--set", "dist=", "--set", f"toolchains.stable={sysroot}",
          "--set", f"toolchains.{compiler}={sysroot}", "--set", f"jobs={host.jobs}", "--format", "json", "test", "--locked"]
    env = {"HOME": str(ours), "CARGO_HOME": str(ours / "cargo")}
    first = sample(host, "first", sr_tree, ours, sr, env, inputs[0])
    baseline = sample(host, "cargo", cargo_tree, theirs, [cargo, "test", "--locked", "--message-format=json"],
                      {"HOME": str(theirs), "CARGO_HOME": str(theirs / "cargo"), "CARGO_BUILD_JOBS": str(host.jobs),
                       "RUSTUP_TOOLCHAIN": compiler}, inputs[1])
    expected = cargo_tests(baseline, set())
    compare(first, expected, "first")
    for name, args in (("repeat", []), ("verify", ["--verify-reuse"])):
        compare(sample(host, name, sr_tree, ours, sr + args, env, inputs[0]), expected, name)


def main(url, pin, version):
    require(sys.platform == "darwin" and os.environ.get("SUBROSA_BENCH_ARCHIVE"), "Supply the signing Mac archive")
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True, timeout=10).strip()
    dest = evidence(revision)
    dest.parent.mkdir(parents=True, exist_ok=True)
    require(not dest.exists(), f"First test already recorded in {dest}")
    out = Path(tempfile.mkdtemp(prefix="attempt-", dir=dest.parent))
    print(f"Private first-test evidence in {out}", flush=True)
    os.environ.pop("SUBROSA_BENCH_STREAM", None)
    host = Host(os.environ["XTASK"], out, 30)
    with native.exclusive(), tempfile.TemporaryDirectory(prefix="sr-", dir="/var/tmp") as temp:
        host.temp = Path(temp)
        plan, = json.loads(host.run([host.xtask, "lab", "run", "ripgrep", "build", native.machine(), "--plan"]))["hosts"]
        save(out / "host-run.json", native.preflight(host, plan))
        binary = native.executable(host, revision)
        require(read(out / "binaries.json")["candidate"]["version"] == f"subrosa {version} ({revision})", "Wrong version")
        trial(host, url, pin, plan["projects"][0]["compiler"], binary)
        rows(out)
        binary.unlink()
    out.rename(dest)
    print(f"Verified first test in {dest}")


if __name__ == "__main__":
    main(*sys.argv[1:])
