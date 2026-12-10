"""Run official native benchmark commands in clean checkouts. Keep all measurements outside those checkouts."""
import argparse
import datetime
import hashlib
import json
import os
import platform
import plistlib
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


def known_tokio_failure(status, log):
    """Match stock Cargo's complete Windows diagnostic for the two Unix-only benchmarks."""
    if status != 1:
        return False
    header = "error: `cargo check --workspace --all-targets --locked --offline --quiet` failed in "
    errors = [line.strip() for line in log.splitlines() if line.lstrip().startswith(("error", "fatal error"))]
    if not errors or not (errors[0].startswith(header) and errors[0].endswith(" (101):")):
        return False
    expected = [line for name in ("fs", "signal") for line in (
        f"error[E0601]: `main` function not found in crate `{name}`",
        f'error: could not compile `benches` (bench "{name}") due to 1 previous error',
    )]
    # The release harness can report its failure after the resource collector reports the Cargo exit.
    footer = errors[-2:] if errors[-1] == "error: lab capture failed" else errors[-1:]
    if re.fullmatch(r"error: (?:.*[\\/])?cargo(?:\.exe)?: it exited with code 1", footer[0], re.IGNORECASE):
        del errors[-len(footer):]
    return sorted(errors[1:]) == sorted(expected)


def run_host(args):
    source = Path(args.source).resolve()
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=False)
    scratch = Path(tempfile.mkdtemp(prefix="sb1-", dir=Path.home() if platform.system()=="Linux" else None))
    started = time.monotonic()
    available = args.minutes * 60
    if args.expires_at:
        available = min(available, args.expires_at - time.time() - 300)
    deadline = started + available
    env = dict(os.environ)
    # The uploaded worktree identifies the driver. Each measured checkout has its own Git revision.
    for inherited in ("DM_SOURCE_REVISION", "DM_SOURCE_STATE", "RUSTC_WRAPPER", "CARGO_TARGET_DIR"):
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
    copies = {}
    boundaries = {}
    failures = None

    def written(cwd):
        if linux:
            device = os.stat(cwd).st_dev
            block = Path(f"/sys/dev/block/{os.major(device)}:{os.minor(device)}").resolve()
            if (block/"partition").is_file():
                block = block.parent
            return int((block/"stat").read_text().split()[6])*512
        if windows:
            query = "(Get-CimInstance Win32_PerfRawData_PerfDisk_PhysicalDisk -Filter " + chr(34) + "Name='_Total'" + chr(34) + ").DiskWriteBytesPersec"
            return int(subprocess.check_output(["powershell.exe","-NoLogo","-NoProfile","-NonInteractive","-Command",query],timeout=20).strip())
        sample = plistlib.loads(subprocess.check_output(["/usr/sbin/ioreg","-a","-r","-c","IOBlockStorageDriver"],timeout=10))
        counts = [node["Statistics"]["Bytes (Write)"] for node in sample if "Bytes (Write)" in node.get("Statistics",{})]
        if not counts:
            raise RuntimeError("The Mac returned no storage device counter")
        return sum(counts)

    def run(label, command, cwd, *, measured=False):
        remaining = int(deadline - time.monotonic())
        if remaining < 60:
            raise RuntimeError("The host measurement deadline expired")
        command = list(map(str, command))
        settings = env.copy()
        if measured:
            settings["SUBROSA_BENCH_BASELINES"] = str(out / "raw" / label)
        if measured and (label.startswith("cargo-") or label in ("worktree-disk","micro","runtime-micro","engine")):
            capture = out / (label + ".resources.json")
            command = ["cargo", "xtask", "lab", "capture", str(capture), str(cwd), "--", *command]
        if measured and linux:
            # sudo-rs clears these paths when it starts the memory scope.
            paths = ("SUBROSA_BENCH_SR", "SUBROSA_BENCH_BASELINES", "TMPDIR")
            command = [str(cwd / ".github/run-with-memory"), "taskset", "-c", "2-7", "env",
                       *(f"{key}={settings[key]}" for key in paths), *command]
        print(f"{label}: {shlex.join(command)}", flush=True)
        writes_before = written(cwd) if measured else None
        mark = time.monotonic()
        free_before = shutil.disk_usage(cwd).free
        log_path = out / (label + ".log")
        with log_path.open("w", encoding="utf-8") as log:
            proc = subprocess.Popen(command, cwd=cwd, stdout=log, stderr=subprocess.STDOUT, env=settings,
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
        written_bytes = written(cwd) - writes_before if writes_before is not None else None
        receipt = {"host_device_writes_bytes": written_bytes, "step": label, "argv": command, "status": status,
                   "host_allocated_delta_bytes": free_before - shutil.disk_usage(cwd).free,
                   "wall_seconds": round(elapsed, 3), "log": log_path.name,
                   "finished_utc": datetime.datetime.now(datetime.timezone.utc).isoformat()}
        with (out / "steps.jsonl").open("a") as stream:
            stream.write(json.dumps(receipt) + "\n")
        if status:
            log_text = log_path.read_text(encoding="utf-8", errors="replace")
            print(log_text[-2500:], flush=True)
            if windows and label == "cargo-tokio-build" and known_tokio_failure(status, log_text):
                boundaries[label] = {"exit": status, "upstream_benchmarks": ["fs", "signal"],
                                     "diagnostic": "E0601", "log": log_path.name}
                (out / "platform-boundaries.json").write_text(json.dumps(boundaries, indent=2) + "\n")
                return log_path
            if measured and failures is not None:
                failures.append(f"{label} exited {status}")
                return log_path
            raise RuntimeError(f"{label} exited {status}")
        return log_path

    def checkout(role, revision):
        tree = scratch / role
        run(role + "-clone", ["git", "clone", "--local", "--no-checkout", str(source), str(tree)], source)
        run(role + "-checkout", ["git", "checkout", "--detach", revision], tree)
        head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=tree, text=True).strip()
        assert head == revision, (head, revision)
        assert not subprocess.check_output(["git", "status", "--porcelain"], cwd=tree)
        return tree

    def executable(role, revision, tree):
        run(role + "-archive", ["cargo", "xtask", "dist", "build"], tree)
        directory = tree / "target/dist/release"
        archive, = [p for p in directory.iterdir() if p.name.endswith((".tar.gz", ".zip"))]
        assert (directory / (archive.name + ".revision")).read_text().strip() == revision
        with archive.open("rb") as stream:
            archive_hash = hashlib.file_digest(stream, "sha256").hexdigest()
        assert archive_hash == (directory / (archive.name + ".sha256")).read_text().split()[0]
        file = out / (role + "-sr" + suffix)
        prefix = archive.name.removesuffix(".tar.gz").removesuffix(".zip")
        if archive.suffix == ".zip":
            with zipfile.ZipFile(archive) as bundle:
                file.write_bytes(bundle.read(prefix + "/sr.exe"))
        else:
            with tarfile.open(archive, "r:gz") as bundle:
                with bundle.extractfile(prefix + "/sr") as binary, file.open("wb") as dest:
                    shutil.copyfileobj(binary, dest)
            file.chmod(0o755)
        version = subprocess.check_output([str(file), "--version"], text=True).strip()
        assert f"({revision})" in version, version
        with file.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        copies[role] = {"revision": revision, "version": version, "exe_sha256": digest, "archive": archive.name,
                        "archive_sha256": archive_hash, "archive_bytes": archive.stat().st_size, "exe_bytes": file.stat().st_size}
        (out / "binaries.json").write_text(json.dumps(copies, indent=2) + "\n")
        return file

    try:
        candidate = checkout("candidate", args.sha)
        if linux and platform.machine()=="x86_64":
            run("shell-prerequisites", ["dpkg-query","-W","bash","zsh","fish"], candidate)
            shutil.copy2("/etc/os-release",out/"os-release")
        run("host", ["cargo", "xtask", "bench", "host"], candidate)
        run("compiler", ["rustc", "-vV"], candidate)
        if windows:
            run("hardware", ["powershell", "-NoProfile", "-Command",
                "$ErrorActionPreference = 'Stop'; "
                "Get-CimInstance Win32_Processor | Format-List Name,NumberOfLogicalProcessors; "
                "Get-CimInstance Win32_OperatingSystem | Format-List Caption,Version,TotalVisibleMemorySize,FreePhysicalMemory; "
                "Get-Volume -DriveLetter C | Format-List FileSystem,Size,SizeRemaining; "
                "if (Get-CimInstance Win32_Service -Filter \"Name='WinDefend'\") { "
                "Get-MpComputerStatus | Format-List RealTimeProtectionEnabled "
                "} else { 'Microsoft Defender service: not installed' }"], candidate)
        elif linux:
            run("hardware", ["lscpu"], candidate)
            run("storage", ["lsblk", "-o", "NAME,TYPE,SIZE,FSTYPE,MOUNTPOINTS"], candidate)
        else:
            power = run("power", ["pmset", "-g", "batt"], candidate).read_text()
            if "AC Power" not in power:
                raise RuntimeError("The Mac needs AC power for the benchmark")
            run("hardware", ["sysctl", "hw.model", "hw.ncpu", "hw.memsize", "machdep.cpu.brand_string"], candidate)
        program = executable("candidate", args.sha, candidate)
        if linux and platform.machine() == "x86_64":
            for shell, check in [("bash", "-n"), ("zsh", "-n"), ("fish", "--no-execute")]:
                script = run("completion-" + shell, [program, "completions", shell], candidate)
                run("parse-" + shell, [shell, check, script], candidate)
        cargo_file = Path(subprocess.check_output(["rustup", "which", "cargo"], cwd=candidate, text=True).strip())
        stock_version = subprocess.check_output([str(cargo_file), "--version"], text=True).strip()
        with cargo_file.open("rb") as stream:
            stock_hash = hashlib.file_digest(stream, "sha256").hexdigest()
        empty_path = subprocess.check_output([str(program), "--version"], env={**env, "PATH":""}, text=True).strip()
        assert empty_path == copies["candidate"]["version"], empty_path
        (out / "distribution.json").write_text(json.dumps({**copies["candidate"], "cargo_version":stock_version,
            "cargo_bytes":cargo_file.stat().st_size,"cargo_sha256":stock_hash,"starts_with_empty_path":True}, indent=2) + "\n")
        baseline = checkout("baseline", args.baseline)
        previous = executable("baseline", args.baseline, baseline)
        assert copies["candidate"]["exe_sha256"] != copies["baseline"]["exe_sha256"]
        env["SUBROSA_BENCH_SR"] = str(program)
        same = out / ("aa-sr" + suffix)
        shutil.copy2(program, same)
        run("aa", ["cargo", "xtask", "lab", "build", "--runs", "1", "--against", same, "ripgrep"], candidate, measured=True)
        run("observer", ["cargo", "xtask", "lab", "observer", "--runs", "1", "ripgrep"], candidate, measured=True)
        workflow_list = run("daily-list", ["cargo", "xtask", "lab", "quick", "--list"], candidate)
        names = [line.split(": ", 1)[0] for line in workflow_list.read_text().splitlines() if ": " in line]
        assert names == "check build edit test doc worktree since coverage lock replay release agents".split(), names
        for workflow in names:
            run("daily-" + workflow, ["cargo", "xtask", "lab", "quick", workflow], candidate, measured=True)
        # Each remaining workload has its own inputs. Keep completed results when another workload fails.
        failures = []
        for project in ["semver", "ripgrep", "tokio", "uv", "zed"]:
            run("fresh-" + project, ["cargo", "xtask", "lab", "fresh-tests", "--runs", "1", "--against", previous, project],
                candidate, measured=True)
        # One pair measures each pinned development build.
        for project in ['semver', 'image', 'serde_json', 'ripgrep', 'tokio', 'uv', 'bevy', 'wasmtime', 'zed', 'iggy']:
            run("cold-" + project, ["cargo", "xtask", "lab", "build", "--runs", "1", "--profile", "dev", project],
                candidate, measured=True)
        run("worktree-disk", ["cargo", "xtask", "lab", "disk"], candidate, measured=True)
        run("micro", ["cargo", "xtask", "bench", "micro"], candidate, measured=True)
        projects = ["semver", "serde_json", "image", "ripgrep", "bevy", "wasmtime",
                    "ws-100-f4-k3", "ws-1000-f4-k3", "ws-10000-f4-k3", "uv", "iggy", "zed", "tokio"]
        if linux and platform.machine() == "aarch64":
            # These three stock Cargo workloads used 128 GiB during the preceding complete campaign.
            projects = [name for name in projects if name not in ("uv", "zed", "iggy")]
        run("runtime-micro", ["cargo", "xtask", "bench", "rt"], candidate, measured=True)
        run("engine", ["cargo", "xtask", "bench", "engine", candidate], candidate, measured=True)
        for project in projects:
            command = ["cargo", "xtask", "bench", "cargo", "--trials", "1", "--project", project]
            if windows and project == "tokio":
                run("cargo-tokio", [*command, "--scenario", "metadata", "--scenario", "locked-resolve"], candidate, measured=True)
                run("cargo-tokio-build", [*command, "--scenario", "check-cold", "--scenario", "check-noop",
                                          "--scenario", "check-edit"], candidate, measured=True)
            else:
                run("cargo-"+project, command, candidate, measured=True)
        if failures:
            raise RuntimeError(", ".join(failures))
    finally:
        if short:
            short.cleanup()
        (out / "host-run.json").write_text(json.dumps({"source": args.sha, "baseline": args.baseline,
            "native_host": platform.platform(), "arch": platform.machine(), "scratch": str(scratch),
            "minutes_budget": args.minutes, "elapsed_seconds": round(time.monotonic()-started, 3)}, indent=2) + "\n")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", default=".")
    parser.add_argument("--sha", required=True)
    parser.add_argument("--baseline", default="d64127b8a8ad73afdd31c8eba1d75076dc450fdc")
    parser.add_argument("--out", required=True)
    parser.add_argument("--minutes", type=int, required=True)
    parser.add_argument("--expires-at", type=int, default=0)
    run_host(parser.parse_args())
