"""Dispatch the Rust plan to native hosts. A host builds one candidate and runs one project at a time."""

import argparse
import base64
import contextlib
import json
import os
import platform
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path

sys.dont_write_bytecode = True
from benchmark import (
    EXE,
    ROOT,
    STREAMED,
    Host,
    Project,
    Refusal,
    bind,
    coverage,
    read,
    require,
    save,
    stop,
    transfer,
)
from benchmark_tools import identify


def machine():
    os_name = {"Darwin": "macos", "Windows": "windows", "Linux": "linux"}[
        platform.system()
    ]
    arch = {"x86_64": "x64", "amd64": "x64", "arm64": "arm64", "aarch64": "arm64"}[
        platform.machine().lower()
    ]
    return f"{os_name}-{arch}"


def executable(host, revision):
    out = host.out
    binary = out / ("sr" + EXE)
    receipt = out / "binaries.json"
    if receipt.exists():
        saved = read(receipt)["candidate"]
        require(
            saved["revision"] == revision
            and host.digest(binary) == [saved["exe_sha256"]],
            "Candidate executable differs from its receipt",
        )
    else:
        if "SUBROSA_BENCH_ARCHIVE" in os.environ:
            archive = Path(os.environ["SUBROSA_BENCH_ARCHIVE"]).resolve()
        else:
            require(
                host.run(["git", "rev-parse", "HEAD"]).strip() == revision,
                "Supply SUBROSA_BENCH_ARCHIVE for a different candidate revision",
            )
            host.run([host.xtask, "dist", "build"], seconds=3600, log=out / "dist.log")
            (archive,) = [
                f
                for f in (ROOT / "target/dist/release").iterdir()
                if f.name.endswith((".tar.gz", ".zip"))
            ]
        name = archive.name.removesuffix(".tar.gz").removesuffix(".zip")
        (digest,) = host.digest(archive)
        require(
            Path(str(archive) + ".revision").read_text().strip() == revision
            and Path(str(archive) + ".sha256").read_text().split()[0]
            == digest.removeprefix("sha256:"),
            "Mismatched archive receipt",
        )
        if archive.suffix == ".zip":
            with zipfile.ZipFile(archive) as bundle:
                binary.write_bytes(bundle.read(name + "/sr.exe"))
        else:
            with tarfile.open(archive, "r:gz") as bundle:
                with (
                    bundle.extractfile(name + "/sr") as source,
                    binary.open("wb") as target,
                ):
                    shutil.copyfileobj(source, target)
        binary.chmod(0o755)
        saved = dict(
            revision=revision,
            archive=archive.name,
            archive_sha256=digest,
            exe_sha256=host.digest(binary)[0],
        )
    version = host.run([binary, "--version"]).strip()
    require(f"({revision})" in version, f"Wrong executable revision. {version}")
    bind(receipt, {"candidate": saved | {"version": version}})
    return binary


def preflight(host, plan):
    info = json.loads(host.run([host.xtask, "lab", "machine"]))
    require(machine() == plan["host"], "Native host mismatch")
    if sys.platform == "darwin":
        require("AC Power" in info["power"], "The Mac requires AC power")
        ram = int(info["memory_bytes"])
    else:
        ram = int(re.search(r"\d+", info["memory"])[0]) * 1024
    require(ram >= (plan["minimum_ram_gib"] - 1) * 2**30, "Insufficient native RAM")
    require(int(info["cores"]) >= plan["jobs"], "Insufficient CPU allocation")
    if os.name == "nt":
        require("windows-msvc" in info["rustc"], "Windows requires MSVC")
    if sys.platform == "linux":
        require(
            os.environ.get("SUBROSA_BENCH_CGROUP"),
            "Linux requires a delegated workload cgroup",
        )
    host.jobs = plan["jobs"]
    host.env["TMP" if os.name == "nt" else "TMPDIR"] = str(host.temp)
    if os.name == "nt":
        host.env["TEMP"] = str(host.temp)
    require(len(str(host.temp)) < 65, "Choose a shorter private temporary directory")
    return info


def requirements(host, p):
    if shutil.disk_usage(host.temp).free < p["disk_gib"] * 2**30:
        raise RuntimeError(f"{p['project']} needs {p['disk_gib']} GiB of free space")
    cargo = host.run(["rustup", "which", "--toolchain", p["compiler"], "cargo"]).strip()
    host.run([cargo, "-V"])
    if p["project"] == "bun" and "SUBROSA_BENCH_BUN" not in os.environ:
        raise RuntimeError(
            "Bun needs its pinned vendor and codegen directory in SUBROSA_BENCH_BUN"
        )
    if p["project"] == "hd-lang" or any(
        step["comparison"] == "clippy" for step in p["steps"]
    ):
        host.run(["rustup", "which", "--toolchain", p["compiler"], "clippy-driver"])
    native = {}
    groups = {step["group"] for step in p["steps"]}
    if "team" in groups:
        team = os.getenv("SUBROSA_BENCH_TEAM", "")
        store, _, verifier = team.partition(" ")
        path = Path(store.removeprefix("dir:"))
        if not (
            store.startswith("dir:")
            and path.is_absolute()
            and (path / "team-v1").is_dir()
            and verifier
        ):
            raise RuntimeError(
                "Set SUBROSA_BENCH_TEAM to a signed directory store and its public verifier"
            )
        native["team"] = team
    if "native" in groups:
        native["cc"] = host.run(
            ["cl"] if os.name == "nt" else ["cc", "--version"], error=os.name == "nt"
        )
    if sys.platform == "linux":
        for library in {
            "bevy": ["alsa", "libudev", "wayland-client"],
            "zed": ["xkbcommon", "fontconfig", "openssl"],
        }.get(p["project"], []):
            native[library] = host.run(["pkg-config", "--modversion", library]).strip()
    return native


@contextlib.contextmanager
def exclusive():
    # One driver owns a native host. The OS releases the lock on interruption.
    with (Path.home() / ".subrosa-lab.lock").open("a+b") as file:
        try:
            if os.name == "nt":
                import msvcrt

                msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl

                fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as error:
            raise RuntimeError("Another benchmark runs on this machine") from error
        yield


def observe(host):
    path = host.out / "observer.json"
    if path.exists():
        return
    control = {}
    for mode in ("off", "on"):
        folder = host.out / "observer" / mode
        folder.mkdir(parents=True, exist_ok=True)
        host.run(
            [
                host.xtask,
                "lab",
                "sample",
                folder,
                "30",
                mode,
                host.temp,
                "--",
                host.temp,
                "--",
                host.sr,
                "--version",
            ]
        )
        control[mode] = read(folder / "measurement.json")
        require(control[mode]["status"] == ["ok"], "Observer control failed")
    save(path, control)


def native(host, plan, driver, candidate):
    out = host.out
    out.mkdir(parents=True, exist_ok=True)
    bind(out / "plan.json", plan)
    with (
        exclusive(),
        tempfile.TemporaryDirectory(
            prefix="sr-", dir=ROOT.anchor if os.name == "nt" else "/tmp"
        ) as tmp,
    ):
        host.temp = Path(tmp)
        info = preflight(host, plan)
        host.tools = identify(host, plan.get("against", []))
        if host.tools:
            info["rustc_wrapper"] = (
                "Private wrappers for Cargo + sccache and Cargo + Kache only"
            )
            info["comparators"] = host.tools
        bind(out / "host.json", info)
        accepted = []
        for p in plan["projects"]:
            try:
                accepted.append((p, requirements(host, p)))
            except (RuntimeError, OSError, subprocess.SubprocessError) as error:
                print(f"{p['project']} blocked. {error}", file=sys.stderr)
                save(
                    out / p["project"] / "failure.json",
                    {"status": "setup", "reason": str(error)},
                )
        if not accepted:
            raise RuntimeError("No project passed preflight")
        host.sr = executable(host, candidate)
        bind(
            out / "host-run.json",
            dict(
                driver=driver,
                source=candidate,
                machine=info,
                host=plan["host"],
                jobs=host.jobs,
                minutes_budget=host.minutes,
                driver_sha256=host.digest(host.xtask)[0],
                candidate=read(out / "binaries.json")["candidate"],
            ),
        )
        observe(host)
        (out / "failure.json").unlink(missing_ok=True)
        failed = len(accepted) != len(plan["projects"])
        for p, libraries in accepted:
            dest = out / p["project"]
            failure = dest / "failure.json"
            try:
                with tempfile.TemporaryDirectory(dir=host.temp) as scratch:
                    project = Project(host, p, Path(scratch))
                    project.libraries = libraries
                    prior = host.resume.get(p["project"])
                    ready = project.execute(prior)
                failure.unlink(missing_ok=True)
                expected = {s["comparison"] for s in p["steps"] if s["score"]}
                failed |= (coverage(dest, p) | ready) != expected
                for tool in host.tools:
                    failed |= coverage(dest, p, tool) != expected
            except (
                OSError,
                RuntimeError,
                ValueError,
                subprocess.SubprocessError,
            ) as error:
                failed = True
                print(f"{p['project']} blocked. {error}", file=sys.stderr)
                save(
                    failure,
                    {
                        "status": "policy" if isinstance(error, Refusal) else "setup",
                        "reason": str(error),
                    },
                )
        if failed:
            raise RuntimeError(f"Incomplete coverage. See {out}")


def native_targets(names):
    defaults = {
        "linux-x64": os.getenv("LINUX_X64_TARGET", "aws-linux-x64"),
        "linux-arm64": os.getenv("LINUX_TARGET", "aws-linux-arm64"),
        "windows-x64": os.getenv("WINDOWS_TARGET", "aws-windows-x64"),
        "macos-arm64": os.getenv("SUBROSA_BENCH_MAC"),
    }
    machine_tool = Path.home() / "dev-machines/dev-machine"
    listing = subprocess.check_output(
        [machine_tool, "list", "subrosa"], text=True, timeout=30
    )
    available = {
        parts[0]: "-".join(parts[2:4])
        for line in listing.splitlines()
        if len(parts := line.split()) >= 4
    }
    missing = [name for name in sorted(names) if available.get(defaults[name]) != name]
    require(not missing, f"Missing native hosts before launch: {', '.join(missing)}")
    return defaults


def previous(host, plan, driver, minutes):
    # Only send accepted identities and receipt digests to a new machine. Never put private logs on a command line.
    out = host.out
    if (out / "plan.json").exists():
        require(read(out / "plan.json") == plan, f"Different selection in {out}")
    saved = {}
    if (out / "host-run.json").exists():
        run = read(out / "host-run.json")
        require(
            run["driver"] == driver == run["source"]
            and run["minutes_budget"] == minutes,
            f"Different revisions or limits in {out}",
        )
        for project in plan["projects"]:
            dest = out / project["project"]
            done = coverage(dest, project)
            if done:
                saved[project["project"]] = [
                    host.digest(dest / "receipt.json")[0],
                    sorted(done),
                ]
    if sum(len(done) for _, done in saved.values()) == sum(
        step["score"] for p in plan["projects"] for step in p["steps"]
    ):
        return None
    return base64.b64encode(json.dumps(saved).encode()).decode()


def main(args):
    driver = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], text=True, timeout=10
    ).strip()
    dirty = subprocess.check_output(
        ["git", "status", "--porcelain"], text=True, timeout=15
    )
    require(
        not dirty,
        f"Commit the driver and use a clean checkout. Changed files\n{dirty[:1600]}",
    )
    candidate = os.getenv("SUBROSA_BENCH_CANDIDATE", driver)
    require(re.fullmatch("[0-9a-f]{40}", candidate), "Use a full candidate commit")
    subprocess.run(
        ["git", "merge-base", "--is-ancestor", candidate, driver],
        check=True,
        timeout=10,
    )
    selection = [args.projects, args.comparisons, args.hosts]
    if args.against is not None:
        selection.extend(["--against", args.against])
    plan = json.loads(
        subprocess.check_output(
            [args.xtask, "lab", "run", *selection, "--plan"], timeout=30
        )
    )
    default = (
        Path.home()
        / ".local/state/subrosa/qualification"
        / f"lab-{driver}"
        / os.environ["SUBROSA_BENCH_PLAN"]
    )
    base = Path(os.getenv("SUBROSA_BENCH_BASELINES", default)).resolve()
    targets = {p["host"]: p for p in plan["hosts"]}
    local = (
        machine()
        if args.local or args.hosts == "macos-arm64" and machine() == args.hosts
        else None
    )
    remote = set(targets) - {local}
    require(
        not args.local or local in targets,
        "The requested local platform does not match this machine",
    )
    require(
        not any(targets[h].get("local") for h in remote),
        "Additional workflows require the local host. Use --local.",
    )
    if "macos-arm64" in remote and not os.getenv("SUBROSA_BENCH_MAC"):
        raise RuntimeError(
            "No configured macOS host. Include --local on an Arm64 Mac or set SUBROSA_BENCH_MAC."
        )
    if remote:
        lanes = ROOT / "scripts/remote/lanes.sh"
        require(
            lanes.is_file() and (Path.home() / "dev-machines/dev-machine").is_file(),
            "Remote hosts require the native lanes launcher and dev-machine",
        )
        require(
            candidate == driver,
            "Remote native builds use a single clean candidate and driver revision",
        )
        configured = native_targets(remote)
    failures = []
    for name, entry in targets.items():
        minutes = int(os.getenv("SUBROSA_BENCH_MINUTES", entry["deadline_minutes"]))
        require(1 <= minutes <= 30 * 24 * 60, "Invalid host budget")
        out = base / name
        print(f"{name} results in {out}", flush=True)
        try:
            host = Host(args.xtask, out, minutes)
            if name in remote:
                checkpoint = previous(host, entry, driver, minutes)
                if checkpoint is None:
                    continue
                subprocess.run(
                    [
                        lanes,
                        driver,
                        out,
                        "lab",
                        name,
                        args.projects,
                        args.comparisons,
                        str(minutes),
                        configured[name],
                        checkpoint,
                    ],
                    timeout=minutes * 60 + 600,
                    check=True,
                )
            else:
                host.resume = json.loads(
                    base64.b64decode(
                        os.getenv("SUBROSA_BENCH_RESUME", "e30="), validate=True
                    )
                )
                native(host, entry, driver, candidate)
        except (
            OSError,
            RuntimeError,
            ValueError,
            subprocess.SubprocessError,
        ) as failure:
            failures.append(f"{name} {failure}")
            if not (out / "plan.json").exists():
                save(out / "plan.json", entry)
            if (
                read(out / "plan.json") == entry
                and not (out / "host-run.json").exists()
            ):
                save(out / "failure.json", {"status": "setup", "reason": str(failure)})
        finally:
            if (out / "plan.json").exists():
                subprocess.run(
                    [
                        sys.executable,
                        ROOT / "benches/benchmark-report.py",
                        out,
                    ],
                    check=True,
                    timeout=120,
                )
    if failures:
        raise RuntimeError("\n".join(failures))


def guest(projects, phases, host, minutes, checkpoint):
    if os.name == "nt":
        # The guest receives a Unix archive. Probe NTFS executable bits before the clean checkout check.
        subprocess.run(["git", "init", "--quiet", "--template="], cwd=ROOT, check=True, timeout=30)
    # Windows ephemeral sessions do not export the Linux archive. Stream the same evidence on every host.
    base = ROOT / "benchmark_results/lab"
    env = dict(
        os.environ,
        SUBROSA_BENCH_BASELINES=str(base),
        SUBROSA_BENCH_MINUTES=minutes,
        SUBROSA_BENCH_RESUME=checkpoint,
        SUBROSA_BENCH_STREAM=str(base / host),
    )
    command = ["cargo", "xtask", "lab", "run", projects, phases, host, "--local"]
    try:
        with subprocess.Popen(
            command, env=env, start_new_session=os.name != "nt"
        ) as proc:
            try:
                setup = int(env.get("SUBROSA_BENCH_SETUP_SECONDS", "0"))
                require(0 <= setup <= 2700, "Invalid setup budget")
                return proc.wait(timeout=int(minutes) * 60 + setup)
            except BaseException:
                stop(proc)
                raise
    finally:
        folder = base / host
        for file in folder.rglob("*.json"):
            if file.name in STREAMED:
                continue
            measured = file.name in ("measurement.json", "allocation.json")
            if not measured or not (file.parent.parent / "result.json").exists():
                transfer(folder, file)


def receive(folder):
    # Validate the host and project receipts before installing any resumed measurements.
    with tempfile.TemporaryDirectory(dir=folder) as stage:
        temp = Path(stage)
        with (folder / "lane.log").open(encoding="utf-8", errors="replace") as log:
            for line in log:
                if line.startswith("LAB "):
                    _, path, payload = line.split()
                    require(
                        re.fullmatch(
                            r"[a-zA-Z0-9_-]+(?:/[a-zA-Z0-9_-]+)*[.]json", path
                        ),
                        "Bad evidence path",
                    )
                    bind(
                        temp / path,
                        json.loads(base64.b64decode(payload, validate=True)),
                    )
        require(
            (temp / "plan.json").is_file(),
            "No native receipt. See " + str(folder / "lane.log"),
        )
        files = list(temp.rglob("*.json"))
        for file in files:
            dest = folder / file.relative_to(temp)
            if dest.exists() and file.name in STREAMED and file.name != "result.json":
                require(
                    read(dest) == read(file),
                    f"Changed conditions in {dest}. Use a separate directory.",
                )
        for file in sorted(files, key=lambda f: f.name == "result.json"):
            dest = folder / file.relative_to(temp)
            dest.parent.mkdir(parents=True, exist_ok=True)
            file.replace(dest)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    if sys.argv[1:2] == ["--guest"]:
        sys.exit(guest(*sys.argv[2:]))
    if sys.argv[1:2] == ["--receive"]:
        try:
            sys.exit(receive(Path(sys.argv[2])))
        except (OSError, ValueError) as failure:
            sys.exit(str(failure))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("xtask", type=Path)
    parser.add_argument("projects")
    parser.add_argument("comparisons")
    parser.add_argument("hosts")
    parser.add_argument("--local", action="store_true")
    parser.add_argument("--against")
    try:
        main(parser.parse_args())
    except KeyboardInterrupt:
        sys.exit(
            "Comparison interrupted. The completed measurements remain in the result directory."
        )
    except (RuntimeError, ValueError, OSError, subprocess.SubprocessError) as failure:
        sys.exit(str(failure))
