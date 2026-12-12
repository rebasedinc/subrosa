"""Run official native benchmark commands in clean checkouts. Keep all measurements outside those checkouts."""
import argparse
import datetime
import hashlib
import json
import os
import platform
import re
import shlex
import signal
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile
from pathlib import Path


def workloads(selection, listing, previous):
    """Use the release driver's inventory. Each command owns one distinct observation per phase."""
    lab = ["cargo", "xtask", "lab"]
    workflows = {}
    cold = {}
    for line in listing.splitlines():
        name, separator, _ = line.partition(": ")
        if not separator or not re.fullmatch("[a-z0-9_-]+", name):
            raise ValueError(f"Invalid quick workflow: {line}")
        group = cold if name.startswith("cold-") else workflows
        if name in group or name in {"fresh-uv", "all", "workflows", "cold", "report"}:
            raise ValueError(f"Duplicate quick workflow: {name}")
        group[name] = [*lab, "quick", name]
    if not cold or not workflows:
        raise ValueError("Incomplete release inventory")
    workflows["fresh-uv"] = [*lab, "fresh-tests", "--against", previous, "uv"]
    commands = workflows | cold
    if selection == "all":
        return commands
    if selection in ("workflows", "cold"):
        return workflows if selection == "workflows" else cold
    if selection in commands:
        return {selection: commands[selection]}
    raise ValueError(f"Unknown workload {selection}. Choose all, workflows, cold or {', '.join(commands)}")


def run_host(args):
    source = Path.cwd()
    if args.minutes < 2:
        raise ValueError("Reserve at least two minutes for the run and report")
    if not all(re.fullmatch("[0-9a-f]{40}", sha) for sha in (args.sha, args.baseline)):
        raise ValueError("The candidate and baseline need full commit IDs")
    subprocess.run(["git", "merge-base", "--is-ancestor", args.sha, "HEAD"], cwd=source, check=True)
    driver = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip()
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=source):
        raise ValueError("The benchmark driver checkout contains local changes")
    out = Path(args.out).resolve()
    if out.is_relative_to(source):
        raise ValueError("Keep the results outside the driver checkout")
    out.mkdir(parents=True, exist_ok=False)
    scratch_dir = tempfile.TemporaryDirectory(prefix="sb1-", dir=Path.home() if platform.system() == "Linux" else None)
    scratch = Path(scratch_dir.name)
    started = time.monotonic()
    deadline = started + args.minutes * 60
    env = {key: value for key, value in os.environ.items() if not key.startswith("SUBROSA_")}
    # Each archive must report the revision of its own checkout.
    for inherited in ("DM_SOURCE_REVISION", "DM_SOURCE_STATE", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER",
                      "CARGO_TARGET_DIR", "CARGO_BUILD_JOBS"):
        env.pop(inherited, None)
    windows = os.name == "nt"
    linux = platform.system() == "Linux"
    short = tempfile.TemporaryDirectory(prefix="", dir="/tmp") if linux else None
    if short:
        # Keep socket paths short and store build data on the checkout volume.
        temporary = Path(short.name) / "t"
        temporary.symlink_to(scratch, target_is_directory=True)
        env["TMPDIR"] = str(temporary)
    suffix = ".exe" if windows else ""
    assets = Path(args.assets).resolve() if args.assets else (out if args.prepare else scratch)
    previous = assets / ("baseline-sr" + suffix)
    commands = {}
    copies = {}
    failures = []
    finished = set()
    accepted = 0

    def run(label, command, cwd, *, measured=False):
        remaining = int(deadline - time.monotonic()) - (45 if measured else 0)
        if remaining < (60 if measured else 1):
            raise RuntimeError("The host measurement deadline expired")
        command = list(map(str, command))
        settings = env.copy()
        if measured:
            settings["SUBROSA_BENCH_BASELINES"] = str(out / "raw" / label)
        if measured and linux:
            # sudo-rs clears these paths when it starts the memory scope.
            paths = ("SUBROSA_BENCH_SR", "SUBROSA_BENCH_BASELINES", "TMPDIR")
            command = [str(source / ".github/run-with-memory"), "--benchmark", "taskset", "-c", "2-7", "env",
                       *(f"{key}={settings[key]}" for key in paths if key in settings), *command]
        print(f"{label}: {shlex.join(command)}", flush=True)
        mark = time.monotonic()
        free_before = shutil.disk_usage(cwd).free
        log_path = out / ("raw/report.md" if label == "report" else label + ".log")
        with log_path.open("w", encoding="utf-8") as log:
            stderr = None if label in ("workloads", "report") else subprocess.STDOUT
            proc = subprocess.Popen(command, cwd=cwd, stdout=log, stderr=stderr, env=settings,
                                    start_new_session=not windows)
            try:
                status = proc.wait(timeout=remaining)
            except subprocess.TimeoutExpired:
                if windows:
                    subprocess.run(["taskkill", "/pid", str(proc.pid), "/t", "/f"], stdout=log, stderr=subprocess.STDOUT,
                                   timeout=20, check=False)
                else:
                    os.killpg(proc.pid, signal.SIGTERM)
                    try:
                        proc.wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        os.killpg(proc.pid, signal.SIGKILL)
                proc.wait(timeout=15)
                status = 124
        elapsed = time.monotonic() - mark
        # This receipt covers setup and cleanup. Only the lab measures the retained files of each tool.
        receipt = {"host_device_writes_bytes": None, "step": label, "argv": command, "status": status,
                   "host_allocated_delta_bytes": free_before - shutil.disk_usage(cwd).free,
                   "wall_seconds": round(elapsed, 3), "log": log_path.relative_to(out).as_posix(),
                   "finished_utc": datetime.datetime.now(datetime.timezone.utc).isoformat()}
        with (out / "steps.jsonl").open("a") as stream:
            stream.write(json.dumps(receipt) + "\n")
        if measured:
            finished.add(label)
        if status:
            with log_path.open("rb") as log:
                log.seek(max(0, log_path.stat().st_size - 2500))
                print(log.read().decode(errors="replace"), flush=True)
            if measured:
                failures.append(f"{label} exited {status}")
                return None
            raise RuntimeError(f"{label} exited {status}")
        return log_path

    def checkout(role, revision):
        tree = scratch / role
        run(role + "-clone", ["git", "clone", "--shared", "--no-checkout", str(source), str(tree)], source)
        run(role + "-checkout", ["git", "checkout", "--detach", revision], tree)
        head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=tree, text=True).strip()
        if head != revision or subprocess.check_output(["git", "status", "--porcelain"], cwd=tree):
            raise ValueError(f"The {role} checkout does not match {revision}")
        return tree

    def executable(role, revision):
        file = assets / (role + "-sr" + suffix)
        if args.assets:
            record = json.loads((assets / "binaries.json").read_text())[role]
        else:
            tree = checkout(role, revision)
            run(role + "-archive", ["cargo", "xtask", "dist", "build"], tree)
            directory = tree / "target/dist/release"
            archive, = [p for p in directory.iterdir() if p.name.endswith((".tar.gz", ".zip"))]
            with archive.open("rb") as stream:
                archive_hash = hashlib.file_digest(stream, "sha256").hexdigest()
            if ((directory / (archive.name + ".revision")).read_text().strip() != revision
                    or (directory / (archive.name + ".sha256")).read_text().split()[0] != archive_hash):
                raise ValueError(f"The {role} archive does not match its release receipt")
            prefix = archive.name.removesuffix(".tar.gz").removesuffix(".zip")
            if archive.suffix == ".zip":
                with zipfile.ZipFile(archive) as bundle:
                    file.write_bytes(bundle.read(prefix + "/sr.exe"))
            else:
                with tarfile.open(archive, "r:gz") as bundle:
                    with bundle.extractfile(prefix + "/sr") as binary, file.open("wb") as dest:
                        shutil.copyfileobj(binary, dest)
            record = {"revision": revision, "archive": archive.name, "archive_sha256": archive_hash,
                      "archive_bytes": archive.stat().st_size}
        with file.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        if args.assets and (record["revision"] != revision or record["exe_sha256"] != digest):
            raise ValueError(f"The {role} executable does not match its archive receipt")
        file.chmod(0o755)
        version = subprocess.check_output([str(file), "--version"], text=True, timeout=20).strip()
        if f"({revision})" not in version or (args.assets and version != record["version"]):
            raise ValueError(f"The {role} executable reports {version}")
        copies[role] = {**record, "version": version, "exe_sha256": digest, "exe_bytes": file.stat().st_size}
        (out / "binaries.json").write_text(json.dumps(copies, indent=2) + "\n")
        return file

    try:
        if not args.prepare:
            listing = run("workloads", ["cargo", "xtask", "lab", "quick", "--list"], source)
            commands = workloads(args.workload, listing.read_text(), previous)
        needs_baseline = args.prepare or "fresh-uv" in commands
        if needs_baseline and args.sha == args.baseline:
            raise ValueError("Test scheduling needs two different product commits")
        run("host", ["cargo", "xtask", "bench", "host"], source)
        run("compiler", ["rustc", "-vV"], source)
        if windows:
            run("hardware", ["powershell", "-NoProfile", "-Command",
                "$ErrorActionPreference = 'Stop'; "
                "Get-CimInstance Win32_Processor | Format-List Name,NumberOfLogicalProcessors; "
                "Get-CimInstance Win32_OperatingSystem | Format-List Caption,Version,TotalVisibleMemorySize,FreePhysicalMemory; "
                "Get-Volume -DriveLetter C | Format-List FileSystem,Size,SizeRemaining; "
                "if (Get-CimInstance Win32_Service -Filter \"Name='WinDefend'\") { "
                "Get-MpComputerStatus | Format-List RealTimeProtectionEnabled "
                "} else { 'Microsoft Defender service: not installed' }"], source)
        elif linux:
            run("hardware", ["lscpu"], source)
            run("storage", ["lsblk", "-o", "NAME,TYPE,SIZE,FSTYPE,MOUNTPOINTS"], source)
        else:
            power = run("power", ["pmset", "-g", "batt"], source).read_text()
            if "AC Power" not in power:
                raise RuntimeError("The Mac needs AC power for the benchmark")
            run("hardware", ["sysctl", "hw.model", "hw.ncpu", "hw.memsize", "machdep.cpu.brand_string"], source)
        env["SUBROSA_BENCH_SR"] = str(executable("candidate", args.sha))
        if needs_baseline:
            executable("baseline", args.baseline)
            if copies["candidate"]["exe_sha256"] == copies["baseline"]["exe_sha256"]:
                raise ValueError("The candidate and baseline executables have the same digest")
        if args.prepare:
            return
        # The lab and its resource collector execute the release driver.
        run("driver-release-harness", ["cargo", "build", "--locked", "--release", "-p", "xtask"], source)
        raw = out / "raw"
        for label, command in commands.items():
            if deadline - time.monotonic() < 105:
                failures.append("out of time for another workflow")
                break
            if run(label, command, source, measured=True) is None:
                continue
            # Only successful commands enter the report. Preserve any partial files beside the command log.
            folder = raw / label
            records = list(folder.glob("*/lab.jsonl"))
            if len(records) != 1 or not records[0].stat().st_size:
                failures.append(f"{label} produced no unique lab record")
                continue
            record = records[0]
            host = raw / record.parent.name
            host.mkdir(exist_ok=True)
            with (host / "lab.jsonl").open("ab") as stream:
                stream.write(record.read_bytes())
            (record.parent / "host.json").replace(host / "host.json")
            record.unlink()
            record.parent.rmdir()
            folder.rmdir()
            accepted += 1
        raw.mkdir(exist_ok=True)
        if accepted:
            env["SUBROSA_BENCH_BASELINES"] = str(raw)
            run("report", ["cargo", "xtask", "bench", "report"], source)
        with (raw / "report.md").open("a", encoding="utf-8") as stream:
            stream.write(f"Completed {accepted} of {len(commands)} commands.\n\n")
            for message in failures:
                stream.write(f"- {message}\n")
            for name in sorted(commands.keys() - finished):
                stream.write(f"- {name} did not start\n")
        if failures:
            raise RuntimeError(", ".join(failures))
    finally:
        if short:
            short.cleanup()
        (out / "host-run.json").write_text(json.dumps({"source": args.sha, "baseline": args.baseline,
            "driver": driver,
            "workload": args.workload, "unreached": [] if args.prepare else sorted(commands.keys() - finished),
            "native_host": platform.platform(), "arch": platform.machine(), "scratch": str(scratch),
            "minutes_budget": args.minutes, "elapsed_seconds": round(time.monotonic()-started, 3)}, indent=2) + "\n")
        scratch_dir.cleanup()


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser()
    parser.add_argument("--sha", required=True)
    baseline = "c2aeb142d5381054eb7516235b3125552165c550"  # subrosa-v0.1.0
    parser.add_argument("--baseline", default=os.environ.get("SUBROSA_BENCH_BASELINE") or baseline)
    parser.add_argument("--out", required=True)
    parser.add_argument("--minutes", type=int, required=True)
    parser.add_argument("--workload", default="all", help="Group or exact command name to measure")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--prepare", action="store_true", help="Build and verify both release archives")
    mode.add_argument("--assets", help="Directory of previously verified native executables and their receipt")
    run_host(parser.parse_args())
