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


DAILY = "check build edit test doc worktree since coverage lock replay release agents".split()
PRODUCT_BENCHES = {"micro", "runtime-micro", "engine"}


def workloads(selection, system, arch, candidate, same, previous):
    """Select commands before building archives or starting a measurement."""
    lab = ["cargo", "xtask", "lab"]
    bench = ["cargo", "xtask", "bench"]
    workflows = {
        "aa": [*lab, "build", "--runs", "1", "--against", same, "ripgrep"],
        "observer": [*lab, "observer", "--runs", "1", "ripgrep"],
        **{"daily-" + name: [*lab, "quick", name] for name in DAILY},
        **{"fresh-" + name: [*lab, "fresh-tests", "--runs", "1", "--against", previous, name]
           for name in ("semver", "ripgrep", "tokio", "uv", "zed")},
        "worktree-disk": [*lab, "disk"],
        "micro": [*bench, "micro"],
        "runtime-micro": [*bench, "rt"],
        "engine": [*bench, "engine", candidate],
    }
    projects = "semver image serde_json ripgrep tokio uv bevy wasmtime zed iggy".split()
    cold = {"cold-" + name: [*lab, "build", "--runs", "1", "--profile", "dev", name] for name in projects}
    cargo = {}
    for name in [*projects, "ws-100-f4-k3", "ws-1000-f4-k3", "ws-10000-f4-k3"]:
        if system == "Linux" and arch == "aarch64" and name in ("uv", "iggy", "zed"):
            # The large-memory cohort owns these stock Cargo commands.
            continue
        command = [*bench, "cargo", "--trials", "1", "--project", name]
        if system == "Windows" and name == "tokio":
            cargo["cargo-tokio"] = [*command, "--scenario", "metadata", "--scenario", "locked-resolve"]
            cargo["cargo-tokio-build"] = [*command, "--scenario", "check-cold", "--scenario", "check-noop",
                                         "--scenario", "check-edit"]
        else:
            cargo["cargo-" + name] = command
    groups = {"workflows": workflows, "cold": cold, "cargo": cargo}
    if selection in groups:
        return groups[selection]
    commands = workflows | cold | cargo
    if selection == "all":
        return commands
    if selection in commands:
        return {selection: commands[selection]}
    raise ValueError(f"Unknown workload for {system} {arch}: {selection}. Choose from {', '.join([*groups, *commands])}")


def run_host(args):
    source = Path(args.source).resolve()
    if not all(re.fullmatch("[0-9a-f]{40}", sha) for sha in (args.sha, args.baseline)):
        raise ValueError("The candidate and baseline need full commit IDs")
    subprocess.run(["git", "merge-base", "--is-ancestor", args.sha, "HEAD"], cwd=source, check=True)
    driver = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip()
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=source):
        raise ValueError("The benchmark driver checkout contains local changes")
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=False)
    scratch_dir = tempfile.TemporaryDirectory(prefix="sb1-", dir=Path.home() if platform.system()=="Linux" else None)
    scratch = Path(scratch_dir.name)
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
    candidate = scratch / "candidate"
    same = out / ("aa-sr" + suffix)
    assets = Path(args.assets).resolve() if args.assets else out
    previous = assets / ("baseline-sr" + suffix)
    commands = workloads(args.workload, platform.system(), platform.machine(), candidate, same, previous)
    needs_baseline = args.prepare or any(label.startswith("fresh-") for label in commands)
    copies = {}
    boundaries = {}
    failures = []
    finished = set()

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
            cwd = source
        if measured and linux:
            # sudo-rs clears these paths when it starts the memory scope.
            paths = ("SUBROSA_BENCH_SR", "SUBROSA_BENCH_BASELINES", "TMPDIR")
            command = [str(source / ".github/run-with-memory"), "taskset", "-c", "2-7", "env",
                       *(f"{key}={settings[key]}" for key in paths if key in settings), *command]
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
        if measured:
            finished.add(label)
        if status:
            log_text = log_path.read_text(encoding="utf-8", errors="replace")
            print(log_text[-2500:], flush=True)
            if windows and label == "cargo-tokio-build" and known_tokio_failure(status, log_text):
                boundaries[label] = {"exit": status, "upstream_benchmarks": ["fs", "signal"],
                                     "diagnostic": "E0601", "log": log_path.name}
                (out / "platform-boundaries.json").write_text(json.dumps(boundaries, indent=2) + "\n")
                return log_path
            if measured:
                failures.append(f"{label} exited {status}")
                return log_path
            raise RuntimeError(f"{label} exited {status}")
        return log_path

    def checkout(role, revision):
        tree = scratch / role
        run(role + "-clone", ["git", "clone", "--local", "--no-checkout", str(source), str(tree)], source)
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
            tree = candidate if role == "candidate" else checkout(role, revision)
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
        if needs_baseline and args.sha == args.baseline:
            raise ValueError("Test scheduling needs two different product commits")
        checkout("candidate", args.sha)
        if linux and platform.machine()=="x86_64":
            run("shell-prerequisites", ["dpkg-query","-W","bash","zsh","fish"], candidate)
            shutil.copy2("/etc/os-release",out/"os-release")
        run("host", ["cargo", "xtask", "bench", "host"], source)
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
        if args.prepare or any(not label.startswith("cargo-") and label not in PRODUCT_BENCHES for label in commands):
            program = executable("candidate", args.sha)
            env["SUBROSA_BENCH_SR"] = str(program)
            if not args.assets:
                if linux and platform.machine() == "x86_64":
                    for shell, check in [("bash", "-n"), ("zsh", "-n"), ("fish", "--no-execute")]:
                        script = run("completion-" + shell, [program, "completions", shell], candidate)
                        run("parse-" + shell, [shell, check, script], candidate)
                cargo_file = Path(subprocess.check_output(["rustup", "which", "cargo"], cwd=candidate, text=True).strip())
                stock_version = subprocess.check_output([str(cargo_file), "--version"], text=True).strip()
                with cargo_file.open("rb") as stream:
                    stock_hash = hashlib.file_digest(stream, "sha256").hexdigest()
                empty_path = subprocess.check_output([str(program), "--version"], env={**env, "PATH":""}, text=True).strip()
                if empty_path != copies["candidate"]["version"]:
                    raise ValueError(f"The executable reports {empty_path} with an empty PATH")
                (out / "distribution.json").write_text(json.dumps({**copies["candidate"], "cargo_version":stock_version,
                    "cargo_bytes":cargo_file.stat().st_size,"cargo_sha256":stock_hash,"starts_with_empty_path":True}, indent=2) + "\n")
            if "aa" in commands and not args.prepare:
                shutil.copy2(program, same)
        if needs_baseline:
            executable("baseline", args.baseline)
            if copies["candidate"]["exe_sha256"] == copies["baseline"]["exe_sha256"]:
                raise ValueError("The candidate and baseline executables have the same digest")
        if args.prepare:
            return
        # The lab and its resource collector execute the release driver.
        run("driver-release-harness", ["cargo", "build", "--locked", "--release", "-p", "xtask"], source)
        if any(label.startswith("daily-") for label in commands):
            listing = run("daily-list", ["cargo", "xtask", "lab", "quick", "--list"], source)
            names = [line.split(": ", 1)[0] for line in listing.read_text().splitlines() if ": " in line]
            if names != DAILY:
                raise ValueError(f"The harness lists unexpected daily workflows: {names}")
        # Build the product's benchmark tools before the resource collector starts.
        unavailable = set()
        for label, uses, prepare in (
            ("product-harness", PRODUCT_BENCHES, ["cargo", "xtask", "bench", "host"]),
            ("product-release-harness", {"runtime-micro", "engine"}, ["cargo", "build", "--release", "--locked", "-p", "xtask"]),
            ("product-model", {"micro"}, ["cargo", "bench", "--locked", "--bench", "model", "--no-run"]),
        ):
            if (commands.keys() & uses) - unavailable:
                try:
                    run(label, prepare, candidate)
                except RuntimeError as error:
                    failures.append(str(error))
                    unavailable.update(uses)
        for label, command in commands.items():
            if label not in unavailable:
                run(label, command, candidate if label in PRODUCT_BENCHES else source, measured=True)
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
    parser.add_argument("--source", default=".")
    parser.add_argument("--sha", required=True)
    # The Windows supervisor assigns each client a PDB endpoint. Older archives key that endpoint as a test input.
    baseline = "3a6f697aafd87111a5b295fc9bf4e6773a893db4" if os.name == "nt" else "d64127b8a8ad73afdd31c8eba1d75076dc450fdc"
    parser.add_argument("--baseline", default=os.environ.get("SUBROSA_BENCH_BASELINE") or baseline)
    parser.add_argument("--out", required=True)
    parser.add_argument("--minutes", type=int, required=True)
    parser.add_argument("--workload", default="all", help="Group or exact command name to measure")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--prepare", action="store_true", help="Build and verify both release archives")
    mode.add_argument("--assets", help="Directory of previously verified native executables and their receipt")
    parser.add_argument("--expires-at", type=int, default=0)
    run_host(parser.parse_args())
