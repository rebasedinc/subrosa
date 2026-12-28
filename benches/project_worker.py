"""Run comparisons in private directories. Keep diagnostics and discard progress output."""
import gzip
import json
import os
import re
import shlex
import shutil
import stat
import subprocess
import tempfile
import threading
import time
import tomllib
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import suppress
from datetime import date, datetime, timedelta, timezone
from functools import reduce
from operator import and_, or_
from pathlib import Path

import buck2
from benchmark import diagnostics, stop
from benchmark_checks import EXE, ROOT
from migration import migrate, records, twin, workspaces
from project_report import BUILDS, EXCEPTIONS, GROUPS, MIGRATION, TOOLS, ranks, verdict
from supply_chain import DATABASE, supply_chain

INDEX = "https://github.com/rust-lang/crates.io-index.git"
XTASK = Path(os.environ.get("XTASK", ROOT / "target/debug" / ("xtask" + EXE)))
SR = Path(os.environ.get("SR", ROOT / "target/debug" / ("sr" + EXE)))
CHANNEL = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
# A project never gets a token, a control file or a compiler override of this session.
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


def stop_rest(proc):
    """Stop what a command leaves behind. A server that a test starts can hold the pipe open."""
    proc.wait()
    stop(proc)


def execute(command, cwd=ROOT, seconds=900, env=ENV, *, with_status=False, merged=False):
    """Run a command to its end. `merged` gives both streams one pipe, as a CI job does. Some tests of Unix do not accept a file."""
    seconds = budget(seconds)
    pipe = merged and os.name != "nt"
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err, subprocess.Popen(
        command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE if pipe else out,
        stderr=subprocess.STDOUT if merged else err, start_new_session=os.name != "nt"
    ) as proc:
        try:
            if pipe:
                threading.Thread(target=stop_rest, args=(proc,), daemon=True).start()
                out.write(proc.communicate(timeout=seconds)[0])
            else:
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
        # A test can print any byte.
        text = out.read().decode(errors="replace" if merged else "strict").strip()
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
        answer = records(text)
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
    elif project.startswith("github:"):
        repository, commit, *_ = project.removeprefix("github:").split()
        checkout(f"https://github.com/{repository}.git", commit, tree)
        # A pinned project without a lock has one here, so each run reads the same dependencies.
        for lock in (ROOT / "benches/locks").glob(f"*-{commit}.lock"):
            shutil.copyfile(lock, tree / "Cargo.lock")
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


def generate_lock(plan, cargo, root, env):
    cutoff = ["--publish-time", plan["published"]] if "published" in plan else []
    execute([cargo, "-Zunstable-options", "generate-lockfile", *cutoff], root, env=env)


def shared_name(test):
    """One name for a test of both tools. They write the example of a generated file with its build directory. The line of an
    example that a macro of a dependency holds differs, because `sr` remaps the path of the dependency. trybuild can print
    what it expects of a file. Cargo gives a program without libtest the name of its crate, and `sr` that of its target."""
    test = re.sub(r"^.*/out/(.*\.rs - )", r"OUT_DIR/\1", test.replace("\\", "/"))
    test = re.sub(r" \(line \d+\)| \[should (pass|fail to compile)\]$", "", test)
    return test if re.search(r"[^\w-]", test) else test.replace("-", "_")


def own_harnesses(tree):
    """The crate names of the test targets that have a harness of their own. A fixture can hold an invalid manifest."""
    names = set()
    for path in tree.rglob("Cargo.toml"):
        with suppress(OSError, ValueError, TypeError, AttributeError):
            targets = tomllib.loads(path.read_text(encoding="utf-8")).get("test", [])
            names |= {str(target.get("name")).replace("-", "_") for target in targets if target.get("harness") is False}
    return names


def cargo_tests(log, own):
    """Count each test of `cargo test` with its outcome. Cargo runs none when one program does not compile. A program that has
    no libtest, or that is in `own`, is one test with the name of its crate, whatever it prints."""
    if not re.search("^ *Finished ", log, re.M):
        raise RuntimeError("cargo does not compile the tests. " + " · ".join(re.findall("^error.*", log, re.M)[:3]))
    found = Counter()
    log = re.sub(r"\x1b\[[0-9;]*m", "", log)  # trybuild prints colors on Windows.
    for program in re.split("^ +(?:Running|Doc-tests) ", log, flags=re.M)[1:]:
        head = program.splitlines()[0]
        crate = re.sub(r"^.*[/\\]|-[0-9a-f]+(\.exe)?\)$", "", head)
        # The unit tests and the documentation tests of a crate can have the name of such a target.
        alone = crate in own and head.endswith(")") and not head.startswith("unittests ")
        if "test result: " in program and not alone:
            for name, word in re.findall(r"test (\S.*?)(?: - should panic)? \.\.\. (\w+)", program):
                found[shared_name(name), {"ok": "passed", "ignored": "ignored"}.get(word, "failed")] += 1
        else:
            found[crate, "failed" if "test failed, to rerun" in program else "passed"] += 1
    return found


def sr_tests(text):
    """Count each test of `sr test` with its outcome. Name the trybuild tests that it replaces with one test for each file. The
    failure of a build script is an error, and no failed crate of the build."""
    events = records(text)
    cases = [(shared_name(event["name"]), event["outcome"]) for event in events if event["type"] == "case"]
    errors = [f"{e['code']} {e['message']}" for e in events if e["type"] == "diagnostic" and e.get("severity") == "error"]
    if errors and not cases or not any(event["type"] == "build" and event["failed"] == [] for event in events):
        raise RuntimeError("sr does not build the tests. " + " · ".join(errors[:3]))
    replaced = {name for e in events if e.get("code") == "SR3004" for name in re.findall("the trybuild test `(.*?)`", e["message"])}
    return Counter(case for case in cases if case[1] != "filtered"), replaced


def compare_tests(row, cargo, sr, run):
    """Compare each test by name. When the tools differ, repeat both runs, because a flaky test is no difference. The row holds
    the tests of Cargo first, so a run of `sr` that gives none is a difference."""
    def kept(tests, replaced=()):
        # trybuild prints a line for each file. The files are tests of `sr` only when it replaces a trybuild test.
        outside = "|".join(map(re.escape, replaced)) or r".*\.rs"
        return Counter({test: count for test, count in tests.items() if not re.fullmatch(outside, test[0])})

    def counts(tests):
        return {outcome: sum(count for (_, end), count in tests.items() if end == outcome) for outcome in ("passed", "failed", "ignored")}

    runs, own = [], own_harnesses(cargo[1])
    while len(runs) < 3 and (not runs or runs[-1][0] != runs[-1][1]):
        theirs = cargo_tests(run(*cargo, seconds=600, merged=True)[1], own)
        row["tests"] = {"cargo": counts(kept(theirs))}
        ours, replaced = sr_tests(run(*sr, seconds=600)[1])
        runs.append((kept(theirs, replaced), ours))
        row["tests"] = dict(zip(TOOLS, map(counts, runs[-1])))
    only = reduce(and_, (a - b for a, b in runs)), reduce(and_, (b - a for a, b in runs))
    flaky = [Counter(test for test in reduce(or_, tests) - reduce(and_, tests) if test[1] == "failed") for tests in zip(*runs)]
    for stage, sides in (("tests", only), ("flaky tests", flaky)):
        names = {tool: [" ".join(test) for test in sorted(tests.elements())] for tool, tests in zip(TOOLS, sides)}
        if any(sides):
            text = ". ".join(f"Only {tool}: {', '.join(tests[:3])} ({len(tests)})" for tool, tests in names.items() if tests)
            row["issues"].append({"stage": stage, "error": text, **names})


def delegate(row, tree, sr, env):
    """Let an agent migrate `tree` with the installed skill. It gets the two requests of the guide, as from a user."""
    tools = tree.with_name("bin")
    tools.mkdir()
    program = f"""#!/bin/bash
unset "${{!CARGO_@}}" "${{!RUSTUP_@}}"
HOME={shlex.quote(env["HOME"])} exec {shlex.join(map(str, sr))} "$@"
"""
    (tools / "sr").write_text(program, encoding="utf-8")
    (tools / "sr").chmod(0o755)
    # The login of the agent is in the real home directory.
    env = env | {"HOME": ENV["HOME"], "PATH": str(tools) + os.pathsep + env["PATH"]}
    execute(["sr", "skill", "install", "--agent", "claude-code"], tree, env=env)
    guide = (ROOT / "docs/people/migrate-cargo.md").read_text(encoding="utf-8")
    assess, change = (re.sub(r"\s*> ", " ", quote).strip() for quote in re.findall(r"(?:^ *> .*\n)+", guide, re.M))
    session, row["agent"] = [], []
    for request in ("/subrosa-migrate " + assess, change):
        # It works alone in a private copy, so it can run these three programs and edit files there, and nothing else.
        answer = json.loads(execute(["claude", "-p", request, *session, "--output-format", "json", "--setting-sources", "project",
                                     "--strict-mcp-config", "--permission-mode", "acceptEdits", "--allowedTools",
                                     "Bash(sr *)", "Bash(cargo *)", "Bash(git *)"], tree, 3600, env))
        if answer["is_error"]:
            raise RuntimeError(f"The agent stopped. {answer['result']}")
        session = ["--resume", answer["session_id"]]
        row["agent"].append({"models": sorted(answer["modelUsage"]), "report": answer["result"]})
    if not (tree / "subrosa.toml").is_file():
        raise RuntimeError("The agent imported nothing")
    execute(["git", "add", "--all"], tree)
    row["patch"] = execute(["git", "diff", "--cached", row["project"].split()[1]], tree)


def build(row, plan, operation, tree, cargo, sr, env, run):
    # Direct Cargo uses our compiler. The Subrosa trial also reads the root toolchain file.
    # Set the same channel in both disposable copies. Migration needs the original file.
    for name in ("rust-toolchain", "rust-toolchain.toml"):
        path = tree / name
        if path.is_file():
            path.unlink()
            text = CHANNEL if name == "rust-toolchain" else f'[toolchain]\nchannel = "{CHANNEL}"'
            path.write_text(text + "\n", encoding="utf-8")
            row.setdefault("toolchain_files", []).append(name)
    if not row["project"].startswith("github:"):
        # Users build a crate as a dependency. There no lint of Cargo or of a later compiler stops the build, and Cargo reads no
        # `.cargo` of the crate.
        manifest, config = tree / "Cargo.toml", tree / ".cargo"
        text = manifest.read_text(encoding="utf-8")
        manifest.write_text(re.sub(r"^\[lints\.cargo[].].*\n(?:[^\[\n].*\n|\n)*", "", text, flags=re.M), encoding="utf-8")
        shutil.rmtree(config, ignore_errors=True)
        config.mkdir()
        (config / "config.toml").write_text('[build]\nrustflags = ["--cap-lints=warn"]\n', encoding="utf-8")
    lock = tree / "Cargo.lock"
    if operation == "graphs":
        # Most crates carry the lock of their author, which decides the graph of both tools.
        lock.unlink(missing_ok=True)
    if not lock.exists():
        generate_lock(plan, cargo, tree, env)
    row["lock"] = execute([XTASK, "sha256", lock]).split()[0]
    native = tree.with_name("native")
    shutil.copytree(tree, native, symlinks=True)
    if operation == "skill":
        delegate(row, native, sr, env)
    options = ["--workspace", "--locked"]
    if row["project"].startswith("github:"):
        options += [word for feature in row["project"].split()[2:] if feature != "build" for word in ("--features", feature)]
    ours = options
    if operation == "graphs":
        # `sr` makes its graph itself, from the versions that `--publish-time` lets Cargo use.
        ours = options[:1]
        (native / "Cargo.lock").unlink()
        (native / ".cargo").mkdir(exist_ok=True)
        age = datetime.now(timezone.utc) - datetime.fromisoformat(plan["published"])
        with (native / ".cargo/config.toml").open("a", encoding="utf-8") as config:
            config.write(f'\n[registry]\nglobal-min-publish-age = "{age // timedelta(minutes=1) + 1} minutes"\n')
    for tool, command, directory in (
        ("cargo", [cargo, "build", "--message-format=json", *options], tree),
        ("sr", [*sr, "--format", "json", "build", *ours], native),
    ):
        try:
            events = run(command, directory, tool, row["issues"])
            if events is None:
                row[tool] = "fails"
                continue
            if tool == "cargo":
                finished = any(e.get("reason") == "build-finished" and e.get("success") is True for e in events)
            else:
                finished = any(e.get("type") == "build" and e.get("failed") == [] for e in events)
            if not finished:
                raise OSError(f"{tool} returned no successful build record")
            row[tool] = "works"
        except (OSError, ValueError, KeyError) as error:
            row["unavailable"] = True
            row[tool] = "timeout" if isinstance(error, TimeoutError) else "unavailable"
            row["issues"].append({"stage": tool, "error": str(error)})
    if row["cargo"] == row["sr"] == "works":
        try:
            if row["project"].endswith(" build"):
                raise RuntimeError("The tests of this project take longer than the limit of a test command")
            compare_tests(row, ([cargo, "test", "--no-fail-fast", *options], tree),
                          ([*sr, "--format", "json", "test", *ours], native), run)
        except (RuntimeError, TimeoutError) as error:
            row["issues"].append({"stage": "tests", "error": str(error)})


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
    report = json.loads(execute([SR, "--set", f"store={directory / 'store'}",
                                 "--format", "json", "audit", "--file", lock], directory))
    if report["type"] != "supply-chain" or report["packages"] != 0:
        raise ValueError("Cannot verify the RustSec snapshot")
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
                checkout = tree if len(roots) == 1 else twin(tree, Path(temp) / "source")
                root = checkout / relative
                if (root / "subrosa.toml").exists():
                    raise ValueError("The selected workspace already has a native manifest")
                lock = root / "Cargo.lock"
                if not lock.exists():
                    if plan["selection"].startswith("pinned"):
                        # A new lock reads other versions each day, so its verdict says nothing about this release.
                        item["refused"] = True
                        continue
                    generate_lock(plan, cargo, root, env)
                if auditing:
                    item["lock"] = digest(lock)
                    item["audits"] = {}
                    supply_chain(root, cargo, sr, run, item, env, plan, digest)
                else:
                    migrate(checkout, root, cargo, sr, run, item, row["project"].endswith(" plan"))
        except (OSError, RuntimeError, ValueError, KeyError) as error:
            item["unavailable"] = True
            item["issues"].append({"stage": "workspace", "error": str(error)})
    # Cargo itself refuses some manifests, such as the input of a test. They say nothing about `sr`.
    judged = [item for item in results if not item.get("refused")]
    if not judged:
        raise ValueError("Cargo refuses each workspace of the project")
    row["workspaces"] = [item["workspace"] for item in judged]
    row["trees"] = {item["workspace"]: item["tree"] for item in judged if item.get("tree")}
    if auditing:
        row["snapshot"] = plan["snapshot"]
        row["tools"] = plan["tools"]
        row["audits"] = {item["workspace"]: dict(lock=item.get("lock"), **item.pop("audits", {})) for item in judged}
    stages, exceptions = (("consistent",), "supply-chain") if auditing else (MIGRATION, "migration")
    verdict(row, judged, stages, EXCEPTIONS.get(exceptions, []), date.today())
    row["issues"] = [item for item in results if item["issues"]]


def channels(tree):
    """Each toolchain that the project names. The check gives its own compiler for each one, as `RUSTUP_TOOLCHAIN` does for Cargo."""
    names = {"stable", CHANNEL}
    for file in filter(Path.is_file, (*tree.rglob("rust-toolchain"), *tree.rglob("rust-toolchain.toml"))):
        text = file.read_text(encoding="utf-8")
        names.add(tomllib.loads(text)["toolchain"].get("channel", "stable") if "[toolchain]" in text else text.strip())
    return sorted(names)


def compare(plan, operation, project, sysroot, jobs):
    row, began = {"project": project, "issues": []}, time.monotonic()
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
            sr = [SR, "--set", f"store={work / 'store'}", "--set", "dist=", "--set", f"jobs={jobs}"]
            for channel in channels(tree):
                sr += ["--set", f"toolchains.{channel}={sysroot}"]
            # Both trial builds and imports report Cargo and rustup overrides as project settings.
            native = {k: v for k, v in env.items() if not k.startswith(("CARGO_", "RUSTUP_"))}

            def run(command, cwd, stage=None, issues=None, **options):
                settings = native if command[0] == sr[0] else env
                if stage is None:
                    return execute(command, cwd, env=settings, with_status=True, **options)
                return run_tool(command, cwd, settings, stage, issues)

            if operation in BUILDS:
                build(row, plan, operation, tree, cargo, sr, env, run)
                if operation == "build" and "buck2" in plan and not project.startswith("github:"):
                    row["buck2"] = buck2.compare(run, project, tree / "Cargo.lock", work / "buck2", Path(plan["programs"]), jobs)
            else:
                if operation == "supply-chain":
                    shutil.copytree(Path(plan["reference"]) / "store", work / "store")
                compare_workspaces(row, plan, tree, cargo, sr, run, env)
            # Temporary checkout paths do not identify the input on another host.
            row = json.loads(json.dumps(row).replace(json.dumps(str(work))[1:-1], "<work>"))
    except (ValueError, RuntimeError, OSError) as error:
        row["unavailable"] = True
        row["issues"].append({"stage": "prepare", "error": str(error)})
    return row | {"seconds": round(time.monotonic() - began)}


def packages(plan, operation, projects, out):
    # Each command also has its own deadline.
    deadline = time.monotonic() + 1350 * 60
    if "SR" not in os.environ:
        execute(["cargo", "build", "--locked", "--quiet", "--bin", "sr"], seconds=1800)
    sysroot = Path(execute(["rustc", "--print", "sysroot"]))
    cores = os.cpu_count() or 1
    # A Mac of GitHub has three CPUs, and most of a check runs on one thread. So it takes two projects at a time.
    workers = min(len(projects), (cores + 1) // 2)

    def check(project):
        LIMIT.end = deadline
        if time.monotonic() >= deadline:
            return None
        # A repository sets the time of the builds, so it takes the CPUs of four crates.
        share = 4 if operation == "build" and project.startswith("github:") else 1
        try:
            return compare(plan, operation, project, sysroot, min(cores, round(cores / workers) * share))
        except Exception as error:  # Each other project keeps its result.
            return {"project": project, "unavailable": True, "issues": [{"stage": "worker", "error": repr(error)}]}

    unavailable = 0
    with (tempfile.TemporaryDirectory() as temp, (out / "rows.jsonl").open("w", encoding="utf-8") as log,
          ThreadPoolExecutor(workers) as pool):
        if operation == "supply-chain":
            plan = prepare_reference(plan, Path(temp).resolve())
        # A repository takes the longest time, so it starts first.
        pending = [pool.submit(check, p) for p in sorted(projects, key=lambda p: not p.startswith("github:"))]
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
    """Compare the graphs of each crate. Return the date of the index, and 50 crates whose graphs differ, the popular ones first."""
    tool = ROOT / "tools/resolve-compare"
    with tempfile.TemporaryDirectory() as temp, ThreadPoolExecutor(1) as pool:
        index, roots = Path(temp) / "index", Path(temp) / "roots"
        fetched = pool.submit(checkout, INDEX, plan["index"], index)
        # The tests prove the meaning of each group and the rule of Buck2. They also build the program.
        execute(["cargo", "test", "--quiet", "--locked", "--release"], tool, 3600)
        fetched.result()
        args = [tool / "target/release/resolve-compare", "campaign", index, out, "--threads", str(os.cpu_count() or 1)]
        if plan["projects"]:
            roots.write_text("".join(project + "\n" for project in plan["projects"]), encoding="utf-8")
            args += ["--roots", roots]
        execute(args, seconds=3 * 3600)
        published = execute(["git", "show", "--no-patch", "--format=%cd", "--date=format-local:%Y-%m-%dT%H:%M:%SZ"], index, env=ENV | {"TZ": "UTC"})
        summary = json.loads((out / "summary.json").read_text(encoding="utf-8")) | {"date": published}
        (out / "summary.json").write_text(json.dumps(summary), encoding="utf-8")
    rank = ranks()
    with (out / "roots.jsonl").open(encoding="utf-8") as rows:
        other = [row["root"] for row in map(json.loads, rows) if row["cargo"]["group"] in GROUPS[1:4]]
    return published, sorted(other, key=lambda root: rank.get(root.split()[0], len(rank)))[:50]
