"""Run comparisons in private directories. Keep diagnostics and discard progress output."""
import gzip
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

from benchmark import diagnostics, stop
from benchmark_checks import EXE, ROOT
from migration import migrate, workspaces
from project_report import MIGRATION
from supply_chain import DATABASE, supply_chain

INDEX = "https://github.com/rust-lang/crates.io-index.git"
XTASK = Path(os.environ.get("XTASK", ROOT / "target/debug" / ("xtask" + EXE)))
CHANNEL = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
# The worker never passes workflow tokens, control files or compiler overrides to a project.
ENV = {k: v for k, v in os.environ.items() if k.upper() in {
    "PATH", "HOME", "USER", "USERPROFILE", "SYSTEMROOT", "COMSPEC", "PATHEXT", "TMPDIR", "TMP", "TEMP",
    "LOCALAPPDATA", "APPDATA", "PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMDATA", "RUSTUP_HOME",
    "LANG", "LC_ALL", "SDKROOT", "DEVELOPER_DIR", "INCLUDE", "LIB", "LIBPATH",
}}
ENV.update(RUSTUP_TOOLCHAIN=CHANNEL, RUSTUP_AUTO_INSTALL="0", CARGO_TERM_COLOR="never",
           GIT_TERMINAL_PROMPT="0", GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
LIMIT = threading.local()


def budget(seconds):
    if hasattr(LIMIT, "end"):
        seconds = min(seconds, int(LIMIT.end - time.monotonic()))
        if seconds < 1:
            raise TimeoutError("The batch reached its time limit")
    return seconds


def execute(command, cwd=ROOT, seconds=900, env=ENV, *, with_status=False):
    seconds = budget(seconds)
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err, subprocess.Popen(
        command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=err, start_new_session=os.name != "nt"
    ) as proc:
        try:
            proc.wait(timeout=seconds)
        except subprocess.TimeoutExpired as exc:
            stop(proc)
            raise TimeoutError(f"{Path(command[0]).name} exceeded {seconds} seconds") from exc
        except BaseException:
            stop(proc)
            raise
        # A killed tool and a worker limit leave no verdict about the project.
        if proc.returncode < 0 or (os.name == "nt" and proc.returncode >= 0x80000000):
            raise OSError(f"{Path(command[0]).name} terminated abnormally ({proc.returncode})")
        if max(out.tell(), err.tell()) > 256 * 1024**2:
            raise OSError(f"{Path(command[0]).name} exceeded the 256 MiB output limit")
        if proc.returncode and not with_status:
            stream = err if err.tell() else out
            stream.seek(max(0, stream.tell() - 8192))
            raise RuntimeError(f"{Path(command[0]).name} exited {proc.returncode}\n{stream.read().decode(errors='replace')}")
        out.seek(0)
        text = out.read().decode().strip()
        if not with_status:
            return text
        err.seek(0)
        return proc.returncode, text, err.read().decode(errors="replace")


def run_tool(command, cwd, env, stage, issues):
    """Return the tool's JSON answer, or None for a rejection with a diagnostic."""
    status, text, stderr = execute(command, cwd, 1800 if stage in ("cargo", "sr") else 900, env, with_status=True)
    start = len(issues)

    def record(**fields):
        item = {"stage": stage, "diagnostic": {k: v for k, v in fields.items() if v}}
        if item not in issues[start:]:
            issues.append(item)

    # Cargo emits manifest and build script warnings outside its JSON stream.
    for line in stderr.splitlines():
        if line.startswith("warning: "):
            record(severity="warning", message=line[9:])
    metadata = command[1] == "metadata"
    if metadata:
        answer = json.loads(text) if not status else None
    else:
        answer = [json.loads(line) for line in text.splitlines() if line]
        for event in answer:
            if event.get("type") == "diagnostic" and event.get("severity") in ("warning", "error"):
                record(**{key: value for key, value in event.items() if key != "type"})
        for level, code, message, locations in diagnostics(answer, cwd):
            record(severity=level, code=code, message=message, locations=locations)
    rejected = any(item["diagnostic"]["severity"] == "error" for item in issues[start:])
    if status and not rejected:
        if "error:" not in stderr:
            raise OSError(f"{Path(command[0]).name} exited {status} without an error diagnostic")
        record(severity="error", message=stderr[stderr.index("error:"):].strip()[:8192], exit=status)
    if status or rejected:
        return None
    return answer


def checkout(url, commit, dest):
    execute(["git", "init", "-q", dest])
    execute(["git", "fetch", "-q", "--depth=1", "--no-tags", url, commit], dest, 1800)
    execute(["git", "checkout", "-q", "--detach", "FETCH_HEAD"], dest, 600)
    if execute(["git", "rev-parse", "HEAD"], dest) != commit:
        raise ValueError("Git returned another revision")


def source(plan, project, work):
    tree = work / "project"
    if "local" in plan:
        shutil.copytree(plan["local"], tree, symlinks=True, ignore=shutil.ignore_patterns(".git", "target"))
    elif "repository" in plan:
        checkout(plan["repository"], project.split()[-1], tree)
    else:
        execute([XTASK, "compat", "unpack", *project.split(), work])
        # The registry store protects its contents. Only this disposable copy can change.
        for file in tree.rglob("*"):
            if not file.is_symlink():
                file.chmod(file.stat().st_mode | stat.S_IWUSR)
    for file in tree.rglob("*"):
        if file.is_symlink() and not file.resolve().is_relative_to(tree):
            raise ValueError(f"Link leaves the project at {file.relative_to(tree)}")
    return tree


def build(row, tree, cargo, sr, env, cutoff, run):
    # Direct Cargo uses our compiler. The Subrosa trial also reads the root toolchain file.
    # Set the same channel in both disposable copies. Migration needs the original file.
    for name in ("rust-toolchain", "rust-toolchain.toml"):
        path = tree / name
        if path.is_file():
            path.unlink()
            text = CHANNEL if name == "rust-toolchain" else f'[toolchain]\nchannel = "{CHANNEL}"'
            path.write_text(text + "\n", encoding="utf-8")
            row.setdefault("toolchain_files", []).append(name)
    lock = tree / "Cargo.lock"
    if not lock.exists():
        execute([cargo, "-Zunstable-options", "generate-lockfile", "--publish-time", cutoff], tree, env=env)
    row["lock"] = execute([XTASK, "sha256", lock]).split()[0]
    native = tree.with_name("native")
    shutil.copytree(tree, native, symlinks=True)
    for tool, command, directory in (
        ("cargo", [cargo, "build", "--locked", "--message-format=json"], tree),
        ("sr", [*sr, "--format", "json", "build", "--locked"], native),
    ):
        try:
            events = run(command, directory, tool, row["issues"])
            if events is None:
                row[tool] = "failed"
                continue
            if tool == "cargo":
                finished = any(e.get("reason") == "build-finished" and e.get("success") is True for e in events)
            else:
                finished = any(e.get("type") == "build" and e.get("failed") == [] for e in events)
            if not finished:
                raise OSError(f"{tool} returned no successful build record")
            row[tool] = "pass"
        except (OSError, ValueError, KeyError) as error:
            row["unavailable"] = True
            row[tool] = "timeout" if isinstance(error, TimeoutError) else "unavailable"
            row["issues"].append({"stage": tool, "error": str(error)})


def prepare_reference(plan, directory):
    """Acquire both representations of the release RustSec pin once per batch."""
    versions = []
    for tool in ("cargo-audit", "cargo-deny"):
        path = shutil.which(tool)
        if not path:
            raise ValueError(f"Missing {tool}. Run cargo xtask tools supply-chain.")
        versions.append(tool + " " + execute([path, "--version"]).split()[1])
        shutil.copy2(path, directory / (tool + EXE))
    checkout("https://github.com/RustSec/advisory-db", plan["rustsec"], directory / DATABASE)
    lock = directory / "Cargo.lock"
    lock.write_text('version = 4\n[[package]]\nname = "seed"\nversion = "1.0.0"\n', encoding="utf-8")
    report = json.loads(execute([ROOT / "target/debug" / ("sr" + EXE), "--set", f"store={directory / 'store'}",
                                 "--format", "json", "audit", "--file", lock], directory))
    if report["type"] != "supply-chain" or report["packages"] != 0:
        raise ValueError("Cannot verify the RustSec snapshot")
    if sys.platform == "linux":
        # The isolated user reads only this public seed through a read-only mount.
        directory.chmod(0o755)
        (directory / "store").chmod(0o755)
    return plan | {"reference": str(directory), "snapshot": report["snapshot"], "tools": versions}


def compare_workspaces(row, plan, tree, cargo, sr, run, env):
    results = []
    roots = workspaces(tree, cargo, run, results)
    auditing = "reference" in plan

    def digest(path):
        return execute([XTASK, "sha256", path]).split()[0]

    for source_root in roots:
        relative = source_root.relative_to(tree)
        item = {"workspace": relative.as_posix(), "issues": []}
        results.append(item)
        try:
            with tempfile.TemporaryDirectory(dir=tree.parent) as temp:
                # Never import a nested workspace in a checkout changed by another import.
                checkout = tree if len(roots) == 1 else shutil.copytree(tree, Path(temp) / "source", symlinks=True)
                root = checkout / relative
                if (root / "subrosa.toml").exists():
                    raise ValueError("The selected workspace already has a native manifest")
                lock = root / "Cargo.lock"
                if not lock.exists():
                    cutoff = ["--publish-time", plan["published"]] if "published" in plan else []
                    execute([cargo, "-Zunstable-options", "generate-lockfile", *cutoff], root, env=env)
                if auditing:
                    item["lock"] = digest(lock)
                    item["audits"] = {}
                    supply_chain(root, cargo, sr, run, item, env, plan, digest)
                else:
                    migrate(checkout, root, cargo, sr, run, item)
        except (OSError, RuntimeError, ValueError, KeyError) as error:
            item["unavailable"] = True
            item["issues"].append({"stage": "workspace", "error": str(error)})
    row["workspaces"] = [item["workspace"] for item in results]
    if any(item.get("unavailable") for item in results):
        row["unavailable"] = True
    stages = ("consistent",) if auditing else MIGRATION
    for stage in stages:
        row[stage] = all(item.get(stage, False) for item in results)
    if auditing:
        row["snapshot"] = plan["snapshot"]
        row["tools"] = plan["tools"]
        row["audits"] = {item["workspace"]: dict(lock=item.get("lock"), **item.pop("audits", {})) for item in results}
    row["issues"] = [item for item in results if item["issues"]]


def compare(plan, operation, project, sysroot, jobs):
    row = {"project": project, "issues": []}
    try:
        with tempfile.TemporaryDirectory() as temp:
            work = Path(temp).resolve()
            tree = source(plan, project, work)
            cargo = sysroot / "bin" / ("cargo" + EXE)
            home = work / "home"
            home.mkdir()
            env = ENV | {"PATH": str(cargo.parent) + os.pathsep + ENV["PATH"], "CARGO_HOME": str(home / ".cargo"),
                         "HOME": str(home), "USERPROFILE": str(home),
                         "CARGO_BUILD_JOBS": str(jobs)}
            sr = [ROOT / "target/debug" / ("sr" + EXE), "--set", f"store={work / 'store'}", "--set", "dist=",
                  "--set", f"jobs={jobs}", "--set", f"toolchains.stable={sysroot}", "--set", f"toolchains.{CHANNEL}={sysroot}"]
            # Both trial builds and imports report Cargo and rustup overrides as project settings.
            native = {k: v for k, v in env.items() if not k.startswith(("CARGO_", "RUSTUP_"))}

            def run(command, cwd, stage=None, issues=None):
                settings = native if command[0] == sr[0] else env
                if stage is None:
                    return execute(command, cwd, env=settings, with_status=True)
                return run_tool(command, cwd, settings, stage, issues)

            if operation == "build":
                build(row, tree, cargo, sr, env, plan["published"], run)
            else:
                if operation == "supply-chain":
                    shutil.copytree(Path(plan["reference"]) / "store", work / "store")
                compare_workspaces(row, plan, tree, cargo, sr, run, env)
            # Temporary checkout paths do not identify the input on another host.
            row = json.loads(json.dumps(row).replace(json.dumps(str(work))[1:-1], "<work>"))
    except (ValueError, RuntimeError, OSError) as error:
        row["unavailable"] = True
        row["issues"].append({"stage": "prepare", "error": str(error)})
    return row


def isolated(plan, operation, project, sysroot, jobs):
    """Keep each Linux project under its own user. Only the parent writes the report."""
    inputs = {key: plan[key] for key in ("published", "repository") if key in plan}
    paths = ["benches", "rust-toolchain.toml", "target/debug/sr", "target/debug/xtask"]
    mounts = [f"{ROOT / path}:/opt/check/{path}" for path in paths] + [f"{sysroot}:/opt/rust"]
    if operation == "supply-chain":
        mounts.append(f"{plan['reference']}:/opt/reference")
        inputs.update(reference="/opt/reference", snapshot=plan["snapshot"], tools=plan["tools"])
    command = [
        "sudo", "-n", "/usr/bin/systemd-run", "--wait", "--pipe", "--quiet", "--collect",
        "-p", "DynamicUser=yes", "-p", "PrivateTmp=yes", "-p", "ProtectHome=tmpfs",
        "-p", "ProtectSystem=strict", "-p", "ProtectProc=invisible", "-p", "PrivateDevices=yes",
        "-p", "InaccessiblePaths=-/run/docker.sock -/run/containerd -/run/credentials",
        "-p", "IPAddressDeny=169.254.0.0/16 fe80::/10 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 fc00::/7",
        "-p", f"RuntimeMaxSec={budget(5400)}", "-p", "BindReadOnlyPaths=" + " ".join(mounts),
        "--setenv=HOME=/tmp", "/usr/bin/python3", "-B", "/opt/check/benches/project_worker.py",
        json.dumps(inputs), operation, project, str(jobs),
    ]
    row = json.loads(execute(command, seconds=5450))
    if row["project"] != project:
        raise ValueError("The isolated worker returned a different project")
    return row


def packages(plan, operation, projects, out, *, local, hosted):
    # Leave time to upload partial results before the job ends. Each command also has its own deadline.
    deadline = time.monotonic() + (310 if hosted and not local else 1350) * 60
    execute(["cargo", "build", "--locked", "--quiet", "--workspace", "--bin", "xtask", "--bin", "sr"], seconds=1800)
    sysroot = Path(execute(["rustc", "--print", "sysroot"]))
    cores = os.cpu_count() or 1
    workers = min(len(projects), max(1, cores // 2), 8)
    run = isolated if sys.platform == "linux" and not local else compare

    def check(project):
        LIMIT.end = deadline
        if time.monotonic() >= deadline:
            return None
        try:
            return run(plan, operation, project, sysroot, cores // workers)
        except (OSError, RuntimeError, ValueError, KeyError) as error:
            return {"project": project, "unavailable": True, "issues": [{"stage": "worker", "error": str(error)}]}

    unavailable = 0
    with (tempfile.TemporaryDirectory() as temp, (out / "rows.jsonl").open("w", encoding="utf-8") as log,
          ThreadPoolExecutor(workers) as pool):
        if operation == "supply-chain":
            plan = prepare_reference(plan, Path(temp).resolve())
        pending = [pool.submit(check, project) for project in projects]
        for count, future in enumerate(as_completed(pending), 1):
            row = future.result()
            if row is None:
                unavailable += 1
                continue
            unavailable += int(row.get("unavailable", False))
            print(json.dumps(row, separators=(",", ":")), file=log, flush=True)
            if count % 25 == 0 or count == len(projects):
                print(f"{operation} completed {count} of {len(projects)}", flush=True)
    if unavailable:
        raise RuntimeError(f"Could not complete {unavailable} comparisons. See the report for the affected inputs.")


def resolution(plan, out):
    tool = ROOT / "tools/resolve-compare"
    execute(["cargo", "build", "--quiet", "--locked", "--release"], tool, 3600)
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        index = work / "index"
        checkout(INDEX, plan["index"], index)
        args = [tool / "target/release/resolve-compare", "campaign", index, work, "--differences",
                "--threads", str(min(16, os.cpu_count() or 1)), "--bound", "10", "--minutes", "600"]
        if plan["projects"]:
            roots = work / "selected.txt"
            roots.write_text("".join(project + "\n" for project in plan["projects"]), encoding="utf-8")
            args += ["--roots", roots]
        try:
            execute(args, seconds=11 * 3600)
        finally:
            if (work / "summary.json").is_file():
                shutil.copyfile(work / "summary.json", out / "summary.json")
                with (work / "differences.jsonl").open("rb") as src, gzip.open(out / "differences.jsonl.gz", "wb") as dst:
                    shutil.copyfileobj(src, dst)


if __name__ == "__main__":
    inputs, operation, project, jobs = sys.argv[1:]
    print(json.dumps(compare(json.loads(inputs), operation, project, Path("/opt/rust"), int(jobs))))
