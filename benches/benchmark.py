"""Run one native project from the Rust lab plan. Only the lab starts timed clients."""

import base64
import contextlib
import json
import os
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import tomllib
from pathlib import Path

import benchmark_tools
from benchmark_checks import (
    EXE,
    LIBRARIES,
    ROOT,
    Incorrect,
    apply,
    cases,
    check_cases,
    prepare_probe,
    replace,
    require,
    verify_build,
    workspace_cases,
)


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


STREAMED = {
    "plan.json",
    "host.json",
    "host-run.json",
    "binaries.json",
    "receipt.json",
    "result.json",
}


def transfer(folder, file):
    print(
        "LAB",
        file.relative_to(folder).as_posix(),
        base64.b64encode(file.read_bytes()).decode(),
        flush=True,
    )


def save(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        "w", dir=path.parent, delete=False, encoding="utf-8"
    ) as stream:
        json.dump(data, stream, ensure_ascii=False, indent=2)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(stream.name, path)
    if stream_root := os.getenv("SUBROSA_BENCH_STREAM"):
        root = Path(stream_root)
        if path.is_relative_to(root):
            if path.name == "result.json":
                for file in path.parent.glob("*/*.json"):
                    if file.name in ("measurement.json", "allocation.json"):
                        transfer(root, file)
            if path.name in STREAMED:
                transfer(root, path)


def bind(path, receipt):
    if path.exists():
        require(
            read(path) == receipt,
            f"Changed inputs in {path}. Use a separate result directory.",
        )
    else:
        save(path, receipt)


# The checkouts that build at the same time. Eight share the CPUs as one job each. Each of the five takes all jobs.
CHECKOUTS = {"tree-5": 5, "tree-8": 8, "tree-8-same": 8}
REQUESTS = ("tree-1", "tree-8", "tree-8-same")


class Refusal(RuntimeError):
    """The project policy stops work before compilation."""


def stop(proc):
    if os.name == "nt":
        subprocess.run(
            ["taskkill", "/pid", str(proc.pid), "/t", "/f"], timeout=15, check=False
        )
    else:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    proc.wait(timeout=15)


class Host:
    def __init__(self, xtask, out, minutes):
        self.xtask = xtask
        self.out = out
        self.minutes = minutes
        self.resume = {}
        self.tools = {}
        self.deadline = time.monotonic() + 60 * minutes
        self.setup_seconds = int(os.getenv("SUBROSA_BENCH_SETUP_SECONDS", "0"))
        require(
            0 <= self.setup_seconds <= 2700,
            "The setup budget must be between 0 and 2700 seconds",
        )
        self.env = {
            k: v
            for k, v in os.environ.items()
            if not k.startswith(
                (
                    "SUBROSA_",
                    "RUST",
                    "CARGO_",
                    "DM_SOURCE_",
                    "GIT_",
                    "SCCACHE_",
                    "KACHE_",
                    "MBX_",
                    "MITTS_",
                    "GITHUB_",
                )
            )
            and k not in {"CI", "MAKEFLAGS", "MFLAGS"}
        }
        self.env.update(
            RUSTC_WRAPPER="",
            RUSTC_WORKSPACE_WRAPPER="",
            RUSTUP_AUTO_INSTALL="0",
            GIT_TERMINAL_PROMPT="0",
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_CONFIG_NOSYSTEM="1",
            CARGO_TERM_COLOR="never",
            CARGO_TERM_PROGRESS_WHEN="never",
        )
        if "SUBROSA_BENCH_CGROUP" in os.environ:
            self.env["SUBROSA_BENCH_CGROUP"] = os.environ["SUBROSA_BENCH_CGROUP"]

    @contextlib.contextmanager
    def setup(self):
        """Spend a separate, bounded setup allowance across the selected projects."""
        if self.deadline <= time.monotonic():
            raise TimeoutError("Host deadline reached")
        if not self.setup_seconds:
            yield
            return
        start = time.monotonic()
        deadline, self.deadline = self.deadline, start + self.setup_seconds
        try:
            yield
        finally:
            elapsed = time.monotonic() - start
            self.setup_seconds -= elapsed
            self.deadline = deadline + elapsed
        if self.setup_seconds < 0:
            raise TimeoutError("Project setup deadline reached")

    def run(
        self,
        command,
        cwd=ROOT,
        *,
        seconds=120,
        extra=None,
        expected=0,
        error=False,
        log=None,
    ):
        seconds = min(seconds, self.deadline - time.monotonic())
        if seconds <= 0:
            raise TimeoutError("Host deadline reached")
        command = list(map(str, command))
        with subprocess.Popen(
            command,
            cwd=cwd,
            env=self.env | (extra or {}),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=os.name != "nt",
        ) as proc:
            try:
                stdout, stderr = proc.communicate(timeout=seconds)
            except BaseException:
                stop(proc)
                raise
        if log:
            log.parent.mkdir(parents=True, exist_ok=True)
            log.write_bytes(stdout + stderr)
        if proc.returncode != expected:
            detail = (stderr or stdout)[-3200:].decode(errors="replace")
            raise RuntimeError(f"{command} exited {proc.returncode} in {cwd}\n{detail}")
        return (stderr if error else stdout).decode().replace("\r\n", "\n")

    def digest(self, *files):
        values = self.run([self.xtask, "sha256", *files]).splitlines()
        return [line.split()[0] for line in values]

    def inventory(self, root, files):
        files = sorted(files)
        result = {}
        for i in range(0, len(files), 64):
            batch = files[i : i + 64]
            for path, digest in zip(batch, self.digest(*batch), strict=True):
                result[path.relative_to(root).as_posix()] = digest
        return result

    def footprint(self, paths):
        try:
            return int(self.run([self.xtask, "lab", "footprint", *paths], seconds=300))
        except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as exc:
            print(f"Disk scan unavailable. {exc}", file=sys.stderr)
            return None


def build_args(p, phase, sr, jobs, token, clippy):
    verb = phase.removeprefix("warm-").removeprefix("edit-")
    if phase.endswith("workspace-test"):
        verb = "test"
    if phase.endswith(("check", "clippy")):
        # `sr check` runs Clippy when the project declares a Clippy lint. `cargo check` never does.
        verb = "clippy" if not sr and (clippy or phase.endswith("clippy")) else "check"
    if verb not in ("check", "test", "doc", "clippy"):
        verb = "build"
    args = [verb, "--locked", "--offline", "-j", str(jobs)]
    if (not sr and phase != "fail-check") or (
        verb == "build" and p["project"] in LIBRARIES
    ):
        args.append("--message-format=json")
    if phase.endswith("release"):
        args.append("--release")
    if phase.startswith("native-"):
        args += ["--features", "pcre2"]
    if verb == "doc":
        args.append("--no-deps")
    if p["features"] and (verb != "test" or p["project"] != "oxc"):
        args += ["--features", p["features"]]
    if phase.endswith("workspace-test"):
        args.append("--workspace")
    elif verb == "test":
        package, harness, case = p["test"]
        args += ["-p", package]
        if case != "*":
            case = cases(p, token)[0][2]
        if sr:
            args.append("kind:lib" if harness == "lib" else f"crate:{harness}")
            if case != "*":
                args.append("test:" + case)
        else:
            args += ["--lib"] if harness == "lib" else ["--test", harness]
            if case != "*":
                args += [case, "--", "--exact"]
    else:
        if p["packages"] == "*":
            args.append("--workspace")
        else:
            for package in p["packages"].split():
                args += ["-p", package]
        if p["project"] == "bun":
            args += ["--kind", "lib"] if sr else ["--lib"]
    return args


def resolve_args(p, phase, sr):
    if phase == "update":
        package = ["unicode-ident"] if sr else ["-p", "unicode-ident"]
        return ["update", "--offline", *package, "--precise", p["unicode_ident"]]
    if sr:
        return ["lock", "--offline"] + (["--locked"] if phase == "locked" else [])
    if phase in ("locked", "add-dep", "remove-dep"):
        return ["metadata", "--offline", "--format-version", "1"] + (
            ["--locked"] if phase == "locked" else []
        )
    return ["generate-lockfile", "--offline"]


def export_kinds(clauses):
    """Compare separate conditions with the equivalent union from earlier exports."""
    groups = {}
    for clause in clauses:
        groups.setdefault(clause["kind"], []).append(clause)
    result = []
    for kind, group in groups.items():
        if len(group) > 1 and all(
            set(c) == {"kind", "target"}
            and (c["target"] or "").startswith("cfg(")
            and c["target"].endswith(")")
            for c in group
        ):
            # Cargo parsed each predicate. Preserve nested expressions, quoted strings and their order.
            predicates = ", ".join(c["target"][4:-1] for c in group)
            result.append({"kind": kind, "target": f"cfg(any({predicates}))"})
        else:
            result.extend(group)
    return result


def graph(metadata, tree, *, original=False):
    # The lock is independently loaded by Cargo. Keep source identities and dependency kinds.
    def clean(name):
        return name.replace(tree.resolve().as_uri(), "workspace:").replace(
            tree.as_uri(), "workspace:"
        )

    nodes = {}
    for node in metadata["resolve"]["nodes"]:
        edges = []
        for edge in node["deps"]:
            kinds = edge["dep_kinds"] if original else export_kinds(edge["dep_kinds"])
            edges.append(
                (edge["name"], clean(edge["pkg"]), json.dumps(kinds, sort_keys=True))
            )
        nodes[clean(node["id"])] = [sorted(node["features"]), sorted(edges)]
    return nodes


def check_update(original, changed, version):
    def entries(lock):
        packages = tomllib.loads(lock.decode())["package"]
        selected = [p for p in packages if p["name"] == "unicode-ident"]
        require(len(selected) == 1, "Expected one unicode-ident in the lock")
        return selected[0], sorted(
            json.dumps(p, sort_keys=True) for p in packages if p not in selected
        )

    old, before = entries(original)
    new, after = entries(changed)
    require(
        old["version"] != version
        and new["version"] == version
        and old["source"] == new["source"],
        "The requested version did not change",
    )
    require(before == after, "Unrelated locked packages changed")


def diagnostics(events, tree):
    def relative(name):
        path = Path(name)
        if path.is_absolute():
            path = path.resolve()
            if path.is_relative_to(tree.resolve()):
                path = path.relative_to(tree.resolve())
        return path.as_posix()

    result = []
    for event in events:
        if event.get("reason") != "compiler-message":
            continue
        m = event["message"]
        if m["level"] in ("warning", "error"):
            locations = [
                (relative(span["file_name"]), span["line_start"], span["column_start"])
                for span in m["spans"]
                if span["is_primary"]
            ]
            result.append(
                (m["level"], (m["code"] or {}).get("code", ""), m["message"], locations)
            )
    return sorted(result)


def public_pages(host, root, evidence):
    """Keep the public HTML. In shared pages the last rustdoc writer can name any documented crate."""
    pages = host.inventory(
        root,
        (
            p
            for p in root.rglob("*.html")
            if p.relative_to(root).parts[:2] != (".subrosa", "base")
        ),
    )
    crates = {
        Path(p).parent.name
        for p in pages
        if len(Path(p).parts) == 2 and Path(p).name == "index.html"
    }
    require(crates, "Missing project documentation")
    save(evidence / "html.json", pages)
    if len(crates) > 1:
        shared = {p: (root / p).read_bytes() for p in ("help.html", "settings.html")}
        save(
            evidence / "shared.json",
            {p: data.decode("utf-8") for p, data in shared.items()},
        )
        for page, data in shared.items():
            values = re.findall(rb' data-current-crate="([^"]*)"', data)
            require(
                len(values) == 1 and (not values[0] or values[0].decode() in crates),
                f"Invalid current crate in {page}",
            )
            pages[page] = data.replace(
                b' data-current-crate="' + values[0] + b'"',
                b' data-current-crate=""',
                1,
            )
    return pages


def inspect_build(p, phase, sr, text, tree, leaf, deep, scratch, rustc, host, evidence):
    events = [json.loads(line) for line in text.splitlines() if line.startswith("{")]
    rebuilds = [
        r["target"]["name"]
        for r in events
        if r.get("reason") == "compiler-artifact" and not r["fresh"]
    ]
    if sr and phase != "fail-check" and not any(
        r.get("reason") == "compiler-artifact" for r in events
    ):
        # The log numbers the build actions first. Test runs and documentation steps can finish in any order.
        (build,) = [r for r in events if r.get("type") == "build"]
        units = build["compiled"] + build["reused"]
        rebuilds = [
            r["crate"]
            for r in events
            if r.get("event") == "end" and r["action"] < units and r["reason"] == "ran"
        ]
        require(len(rebuilds) == build["compiled"], "Incomplete build action log")
    warnings = diagnostics(events, tree)
    if phase.endswith("workspace-test"):
        output = workspace_cases(sr, events, text)
    elif phase.endswith("test"):
        output = check_cases(p, sr, events, text, leaf)
    elif phase == "fail-check":
        require(
            text.splitlines().count(f"error: {leaf}") == 1
            and f'compile_error!("{leaf}");' in text,
            "Missing expected compile error or source line",
        )
        output = re.findall(
            r"--> (.+?:\d+:\d+)\n\s*\|\n\d+ \| compile_error!", text.replace("\\", "/")
        )
        require(
            len(output) == 1 and output[0].startswith(p["leaf"] + ":"),
            "Wrong diagnostic location",
        )
    elif phase.endswith(("check", "clippy")):
        if phase in ("edit-check", "edit-clippy", "fix-check"):
            require(
                any(leaf in message for _, _, message, _ in warnings),
                "Missing the edited diagnostic",
            )
        require(
            any(
                r.get("type") == "build" or r.get("reason") == "build-finished"
                for r in events
            ),
            "Missing check completion",
        )
        output = None
    elif phase.endswith("doc"):
        output = public_pages(host, tree / "target/doc", evidence)
    else:
        root = tree / "target" / ("release" if phase.endswith("release") else "debug")
        if phase == "team-release" and sr:
            require(
                any(
                    r.get("type") == "remote-cache" and r.get("hits", 0) > 0
                    for r in events
                ),
                "No verified signed library hit in the fresh store",
            )
        output = verify_build(
            p, root, tree, leaf, deep, scratch, rustc, host.run, events
        )
        if phase.startswith("native-"):
            result = host.run(
                [
                    root / ("rg" + EXE),
                    "--no-config",
                    "--pcre2",
                    "-o",
                    "(?<=nee)dle",
                    "one.txt",
                ],
                scratch,
            )
            require(result == "dle\n", "PCRE2 lookbehind produced the wrong match")
    if phase == "saved":
        formatted = (evidence / "formatted").read_bytes()
        require(leaf.encode() in formatted, "Formatter lost the saved edit")
        steps, previous = [], []
        for part in ("edit-check", "edit-test"):
            log = (evidence / part).read_text(encoding="utf-8")
            result, compiled = inspect_build(
                p, part, sr, log, tree, leaf, deep, scratch, rustc, host, evidence
            )
            steps.append(result)
            previous.extend(compiled)
        output = formatted, steps, output
        rebuilds = previous + rebuilds
    return (warnings, output), rebuilds


def pending(steps, complete):
    """An accepted pair never returns as scored work. A missing descendant can need untimed preparation."""
    wanted = {s["comparison"] for s in steps if s["score"]} - complete
    deps = {p for s in steps if s["comparison"] in wanted for p in s["prerequisites"]}
    return {
        s["comparison"]: s | {"score": s["comparison"] in wanted}
        for s in steps
        if s["comparison"] in wanted | deps
    }


COUNTERS = (
    "cpu_ns",
    "peak_bytes",
    "read_bytes",
    "write_bytes",
    "initial_bytes",
    "workspace_peak_bytes",
    "retained_bytes",
)


def unavailable(row, baseline="cargo"):
    return [
        f"{arm}.{key}"
        for arm in (baseline, "sr")
        for key in COUNTERS
        if row[arm].get(key) is None
    ]


def comparison(folder, row, arm):
    if arm == "cargo":
        return row
    file = folder / arm / "comparison.json"
    if not file.exists() or row["status"] not in ("pass", "missing counters"):
        return {
            "status": "unfinished"
            if row["status"] in ("pass", "missing counters")
            else row["status"],
            "reason": row.get("reason", ""),
            "step": row["step"],
        }
    item = read(file)
    require(
        item["nonce"] == row["nonce"] and item["arm"] == arm,
        f"Mismatched {arm} comparison",
    )
    return item | {key: row[key] for key in ("step", "receipt", "sr")}


def coverage(out, project, baseline="cargo"):
    complete = set()
    for step in project["steps"]:
        name = step["comparison"]
        path = out / name / "result.json"
        if not step["score"] or not path.exists():
            continue
        row = comparison(path.parent, read(path), baseline)
        if row["status"] in ("pass", "missing counters", "different graphs"):
            receipt = read(out / "receipt.json")
            require(
                row["step"] == step
                and row["receipt"] == receipt
                and receipt["scope"] == project
                and receipt["host"] == read(out.parent / "host-run.json"),
                f"Invalid receipt for {name}",
            )
            count = CHECKOUTS.get(name, 1)
            for arm in (baseline, "sr"):
                cost = row[arm]
                folder = path.parent / arm
                sample = read(folder / "measurement.json") | read(
                    folder / "allocation.json"
                )
                clients = sample["client_ns"]
                if name == "fail-check":
                    require(
                        0 < sample["diagnostic_ns"] <= sample["wall_ns"],
                        "Invalid diagnostic time",
                    )
                if arm in ("sccache", "kache"):
                    # The private service runs outside the measured process tree.
                    sample.update(
                        cpu_ns=None, peak_bytes=None, read_bytes=None, write_bytes=None
                    )
                require(
                    all(k in cost and cost[k] == v for k, v in sample.items())
                    and len(clients) == count
                    and all(type(n) is int and n > 0 for n in clients)
                    and sample["wall_ns"] == max(clients)
                    and sample["status"]
                    == ["expected error" if name == "fail-check" else "ok"] * count,
                    f"Missing or mismatched {name} measurement",
                )
                for field in COUNTERS:
                    value = cost[field]
                    require(
                        value is None or type(value) is int and value >= 0,
                        f"Invalid {name} {field}",
                    )
                start, end = cost["initial_bytes"], cost["retained_bytes"]
                require(
                    cost["growth_bytes"]
                    == (None if None in (start, end) else end - start),
                    f"Inconsistent storage growth for {name}",
                )
            missing = unavailable(row, baseline)
            require(
                sorted(row["missing"]) == sorted(missing),
                f"Incorrect counter inventory for {name}",
            )
            if row["status"] == "different graphs":
                require(name == "lock", "Only a new lock can have two different graphs")
            else:
                require(
                    row["status"] == ("missing counters" if missing else "pass"),
                    f"Incorrect coverage for {name}",
                )
            complete.add(name)
    return complete


def discard(path):
    # TemporaryDirectory restores permissions on read-only cache directories during cleanup.
    with tempfile.TemporaryDirectory(dir=path.parent) as trash:
        path.rename(Path(trash) / path.name)


def snapshot(source, dest):
    links = {}

    def copy(src, dst):
        info = os.stat(src, follow_symlinks=False)
        # Leave sockets and other communication endpoints with the live service.
        if not stat.S_ISREG(info.st_mode):
            return
        if info.st_nlink < 2:
            shutil.copy2(src, dst)
            return
        # A split debug file and its pin must name one file in each private store.
        key = (info.st_dev, info.st_ino)
        if key in links:
            os.link(links[key], dst)
        else:
            links[key] = shutil.copy2(src, dst)

    shutil.copytree(source, dest, symlinks=True, copy_function=copy)


def settle(paths):
    """Give each tool a quiet disk and its files in memory. Else the writes of a clean build delay the next tool."""
    if os.name == "nt":
        # Only an administrator can open a volume. For another user, the reads below give Windows time for its writes.
        with contextlib.suppress(PermissionError):
            volume = os.open(rf"\\.\{paths[0].drive}", os.O_RDWR | os.O_BINARY)
            try:
                os.fsync(volume)
            finally:
                os.close(volume)
    else:
        os.sync()
    for path in paths:
        for file in path.rglob("*"):
            # The service of a compiler cache can remove a file at any time.
            with contextlib.suppress(FileNotFoundError):
                if file.is_file():
                    file.read_bytes()


def failure(exc):
    if isinstance(exc, (TimeoutError, subprocess.TimeoutExpired)):
        return {"status": "unfinished", "reason": str(exc)}
    return {
        "status": "incorrect" if isinstance(exc, Incorrect) else "failed",
        "reason": str(exc),
    }


class Project:
    def __init__(self, host, p, work):
        self.host, self.p, self.work = host, p, work
        self.run = host.run
        self.out = host.out / p["project"]
        self.out.mkdir(exist_ok=True)
        self.seed = work / "sources"
        self.stock = work / "stock"
        self.native = work / "native"
        self.jobs = 2 if p["project"] == "hd-lang" else host.jobs
        self.state = {}
        self.settings = {}
        self.failed = {}
        self.trust = []
        self.clippy = False
        self.fresh = ""
        self.review = None
        self.review_files = []
        directory = os.getenv("SUBROSA_BENCH_REVIEWS")
        if directory:
            folder = Path(directory) / f"{p['project']}-{p['revision']}"
            if folder.exists():
                folder = folder.resolve(strict=True)
                require(
                    not folder.is_relative_to(ROOT) and not folder.is_relative_to(work),
                    "Keep benchmark approvals outside the checkouts",
                )
                self.review = folder

    @property
    def linker(self):
        return (
            self.cargo.parent.parent
            / "lib/rustlib/x86_64-pc-windows-msvc/bin/rust-lld.exe"
        )

    def environment(self, home):
        env = {
            "RUSTUP_TOOLCHAIN": self.p["compiler"],
            "CARGO_HOME": str(home / "cargo"),
            "PATH": str(self.cargo.parent) + os.pathsep + self.host.env["PATH"],
        }
        if os.name == "nt":
            # Match Subrosa's MSVC linker. A link.exe telemetry process can outlive Cargo.
            env["CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER"] = str(self.linker)
        if self.p["project"] == "helix":
            env["HELIX_DISABLE_AUTO_GRAMMAR_BUILD"] = "1"
        return env

    def tool(self, home, sr):
        if not sr:
            return [self.cargo]
        sysroot = self.cargo.parents[1]
        return [
            self.host.sr,
            "--set",
            f"store={home / 'store'}",
            "--set",
            "dist=",
            "--set",
            f"toolchains.stable={sysroot}",
            "--set",
            f"toolchains.{self.p['compiler']}={sysroot}",
            *self.trust,
            "--format",
            "json",
        ]

    def approvals(self):
        """Load only operator-supplied reviews for this release. Keep their bytes in the input digests."""
        folder = self.review
        files = [folder / "original.toml", folder / "reviewed.toml"]
        if (folder / "deny.toml").is_file():
            shutil.copyfile(folder / "deny.toml", self.stock / "deny.toml")
            self.probes.append("deny.toml")
        if (folder / "fresh.toml").is_file():
            files.append(folder / "fresh.toml")
            self.fresh = files[-1].read_text(encoding="utf-8")
            policy = tomllib.loads(self.fresh)
            require(
                list(policy) == ["policy"]
                and list(policy["policy"]) == ["allow"]
                and list(policy["policy"]["allow"]) == ["publish-age"],
                "Expected only publication age reviews",
            )
        if (folder / "trust").is_file():
            files.extend([folder / "trust", folder / "advisories.note"])
            verifier = (folder / "trust").read_text(encoding="utf-8").strip()
            self.trust = [
                "--set",
                f"advisory-dir={folder}",
                "--set",
                f"advisory-trust={verifier}",
            ]
        self.review_files = files

    def fresh_lock(self, tree, sr):
        (tree / "Cargo.lock").unlink()
        if sr:
            (tree / "subrosa.lock").unlink()
            if self.fresh:
                with (tree / "subrosa.toml").open("a", encoding="utf-8") as stream:
                    stream.write(self.fresh)

    def apply_reviews(self, tree):
        if not self.review:
            return
        original, reviewed = [
            path.read_text(encoding="utf-8") for path in self.review_files[:2]
        ]
        before, after = (tomllib.loads(text) for text in (original, reviewed))
        require(
            list(before) == list(after) == ["exceptions"],
            "Expected only exception reviews",
        )
        for old, new in zip(before["exceptions"], after["exceptions"], strict=True):
            for field in ("reason", "expires"):
                old[field] = new[field]
        require(before == after, "The review changed the scope of an exception")
        replace(tree / "subrosa.toml", original, reviewed)

    def checkout(self):
        p = self.p
        path = (
            Path(os.getenv("SUBROSA_BENCH_DIR", Path.home() / ".cache/subrosa-bench"))
            / p["project"]
        )
        self.run(["git", "init", "-q", self.stock])
        # A compatibility checkout can contain only the older control revision.
        source = p["url"]
        if (path / ".git").exists() and self.run(
            ["git", "rev-parse", f"--disambiguate={p['revision']}"], path
        ).strip() == p["revision"]:
            source = path.resolve()
        self.run(
            [
                "git",
                "-c",
                "protocol.file.allow=always",
                "fetch",
                "--quiet",
                "--depth=1",
                source,
                p["revision"],
            ],
            self.stock,
            seconds=900,
        )
        self.run(["git", "checkout", "--quiet", "--detach", p["revision"]], self.stock)
        self.run(
            ["git", "submodule", "update", "--init", "--recursive", "--depth=1"],
            self.stock,
            seconds=600,
        )
        self.modules = [
            line.split("\t", 1)[1]
            for line in self.run(
                ["git", "ls-files", "--stage"], self.stock
            ).splitlines()
            if line.startswith("160000 ")
        ]
        self.inputs["submodules"] = self.run(
            ["git", "submodule", "status", "--recursive"], self.stock
        ).splitlines()
        lock = ROOT / "benches/locks" / f"{p['project']}-{p['revision']}.lock"
        if lock.is_file():
            shutil.copyfile(lock, self.stock / "Cargo.lock")
        require(
            self.host.digest(self.stock / "Cargo.lock") == [p["lock"]],
            "Benchmark lock digest changed",
        )
        self.original = (self.stock / "Cargo.lock").read_bytes()
        if p["project"] == "bun":
            self.bun()
        prepare_probe(p, self.stock)
        self.probes = [p["leaf"], p["deep"]]
        if self.review:
            self.approvals()
        self.copy(self.stock, self.native)

    def bun(self):
        study = read(ROOT / "benchmarks/bun/comparison.json")["workspace_codegen"]
        base = Path(os.environ["SUBROSA_BENCH_BUN"]).resolve()
        info = read(base / "inputs.json")
        require(
            info["revision"] == self.p["revision"] and info["codegen"] == study,
            "Bun requires its pinned WebKit, patched vendor libraries and generated Rust inputs",
        )
        for name in ["vendor/lolhtml", "vendor/rust-argon2", study["output"]]:
            shutil.copytree(
                base / name,
                self.stock / name,
                symlinks=True,
                ignore=shutil.ignore_patterns(".git", "target"),
            )
        files = [self.stock / study["output"] / f for f in study["generated"]]
        require(
            self.host.digest(*files) == info["digests"], "Bun generated inputs differ"
        )
        self.inputs["bun"] = info

    def copy(self, source, dest):
        self.run(
            ["git", "worktree", "add", "--quiet", "--detach", dest, self.p["revision"]],
            self.stock,
        )
        # Copy just the pinned probe, lock and native import. Each target starts empty.
        for name in [*self.probes, "Cargo.lock"]:
            shutil.copyfile(source / name, dest / name)
        if (source / "subrosa.toml").is_file():
            for name in ["subrosa.toml", "subrosa.lock", "subrosa.*.lock"]:
                for file in source.rglob(name):
                    if "target" not in file.relative_to(source).parts:
                        shutil.copyfile(file, dest / file.relative_to(source))
        if (dest / ".gitmodules").exists():
            for relative in self.modules:
                shutil.copytree(
                    self.stock / relative,
                    dest / relative,
                    dirs_exist_ok=True,
                    symlinks=True,
                    ignore=shutil.ignore_patterns(".git"),
                )
        if self.p["project"] == "bun":
            for name in ["vendor", "build/debug/codegen"]:
                shutil.copytree(source / name, dest / name, symlinks=True)

    def prepare(self):
        p = self.p
        self.cargo = Path(
            self.run(["rustup", "which", "--toolchain", p["compiler"], "cargo"]).strip()
        )
        self.rustc = self.cargo.with_name("rustc" + EXE)
        if os.name == "nt":
            self.libraries["rust-lld"] = self.host.digest(self.linker)[0]
        self.inputs = dict(
            host=read(self.host.out / "host-run.json"),
            scope=p,
            native=self.libraries,
            rustc=self.run([self.rustc, "-vV"]),
            cargo=self.run([self.cargo, "-V"]),
            compiler_digests=self.host.digest(self.rustc, self.cargo),
            jobs=self.jobs,
        )
        self.checkout()
        if p["project"] == "hd-lang":
            version = (self.stock / ".node-version").read_text().strip()
            if not shutil.which("node", path=self.host.env["PATH"]):
                raise RuntimeError(f"hd-lang needs Node.js {version} on PATH")
            actual = self.run(["node", "--version"]).strip()
            if actual != f"v{version}":
                raise RuntimeError(
                    f"hd-lang needs Node.js {version} on PATH. Found {actual}"
                )
            self.libraries["node"] = actual
        timings = {}
        for arm in ["cargo", "sr"] + (["mitts"] if "mitts" in self.host.tools else []):
            sr = arm == "sr"
            tree = self.native if sr else self.stock
            home = self.seed / arm
            home.mkdir(parents=True)
            tool, env = self.tool(home, sr), self.environment(home)

            def setup(label, args, cwd=tree):
                started = time.monotonic_ns()
                try:
                    self.run(
                        [*tool, *args],
                        cwd,
                        extra=env,
                        seconds=1800,
                        log=self.out / f"{label}.log",
                    )
                finally:
                    timings[label] = time.monotonic_ns() - started
                    save(self.out / "setup-ns.json", timings)

            if sr:
                setup("import", ["import"])
                self.apply_reviews(tree)
            if arm == "mitts":
                tool = [self.host.tools[arm]["path"]]
                env["MITTS_CACHE_DIR"] = str(home / "cache")
            setup(arm + "-fetch", ["fetch", "--locked"])
            if sr:
                manifest = tomllib.loads(
                    (tree / "subrosa.toml").read_text(encoding="utf-8")
                )
                self.clippy = "clippy" in manifest.get("lints", {})
                if "supply-chain" in manifest.get("policy", {}).get("required", []):
                    try:
                        setup("policy", ["audit"])
                    except RuntimeError as failure:
                        raise Refusal(str(failure)) from failure
            # A locked fetch omits alternative versions and the index entries for a fresh resolution.
            # Let each resolver stage those inputs in a disposable checkout before we freeze its home.
            for step in p["steps"]:
                phase = step["comparison"]
                if phase not in ("lock", "update"):
                    continue
                label = ("sr-" if sr else "cargo-") + phase
                stage = self.work / label
                self.copy(tree, stage)
                if phase == "lock":
                    self.fresh_lock(stage, sr)
                args = resolve_args(p, phase, sr)
                args.remove("--offline")
                setup(label + "-prepare", args, stage)
                setup(label + "-fetch", ["fetch", "--locked"], stage)
                if sr:
                    setup(label + "-export", ["export", "--locked", "--offline"], stage)
                    self.run(
                        [self.cargo, "fetch", "--locked"],
                        stage,
                        extra=self.environment(self.seed / "cargo"),
                        seconds=1800,
                        log=self.out / (label + "-verify.log"),
                    )
            require(
                (tree / "Cargo.lock").read_bytes() == self.original,
                "Setup changed Cargo.lock",
            )
        self.inputs["sources"] = self.host.digest(
            *(self.stock / path for path in self.probes),
            self.native / "subrosa.toml",
            self.native / "subrosa.lock",
            *self.review_files,
        )
        # Fetch notes bind registry URLs to source digests. Parsed caches can differ for identical inputs.
        indexes = (
            f
            for pattern in (
                "cargo/cargo/registry/index/*/.cache/**/*",
                "sr/store/fetches-v*/*",
                "mitts/cache/sources/*/Cargo.toml",
            )
            for f in self.seed.glob(pattern)
            if f.is_file()
        )
        manifest = self.work / "index.json"
        save(manifest, self.host.inventory(self.seed, indexes))
        self.inputs["index"] = self.host.digest(manifest)[0]
        bind(self.out / "receipt.json", self.inputs)
        save(self.out / "index.json", read(manifest))

    def edit(self, tree, phase, token, sr, row):
        p = self.p
        history = self.state.setdefault(tree, {})
        leaf, deep = history.get("current", ("", ""))
        if phase in (
            "leaf",
            "deep",
            "native-edit",
            "edit-check",
            "edit-test",
            "saved",
            "tree-5",
            *REQUESTS,
            "tree-edit",
            "tree-next",
            "edit-clippy",
            "fail-check",
            "fix-check",
        ):
            if phase in ("fail-check", "fix-check"):
                shutil.copyfile(self.stock / p["leaf"], tree / p["leaf"])
            if phase == "saved":
                apply(p, tree, "edit-test", token)
            row["edit"] = apply(p, tree, "edit-check" if phase == "saved" else phase, token)
            if phase == "deep":
                deep = token
            else:
                leaf = token
        elif phase in ("edit-again", "tree-edit-again", "undo", "redo"):
            next_leaf = token
            if phase in ("undo", "redo"):
                next_leaf = history["leaf" if phase == "undo" else "edit-again"][0]
            replace(tree / p["leaf"], leaf, next_leaf)
            row["edit"] = p["leaf"]
            leaf = next_leaf
        elif phase in ("switch-away", "switch-back"):
            # The Git operations and writes finish before the timed build starts.
            if phase == "switch-away":
                commit = [
                    "git",
                    "-c",
                    "user.name=Lab",
                    "-c",
                    "user.email=lab@localhost",
                    "commit",
                    "-qm",
                ]
                self.run([*commit, "Current edit", "--", p["leaf"], p["deep"]], tree)
                replace(tree / p["deep"], deep, token)
                self.run([*commit, "Alternate dependency", "--", p["deep"]], tree)
                self.run(["git", "switch", "--detach", "HEAD^"], tree)
                self.run(["git", "switch", "--detach", "-"], tree)
                deep = token
            else:
                self.run(["git", "switch", "--detach", "HEAD^"], tree)
                deep = history["redo"][1]
            row["edit"] = p["deep"]
        elif phase == "lock":
            self.fresh_lock(tree, sr)
        elif phase == "clippy" and sr:
            manifest = tree / "subrosa.toml"
            if "clippy" not in tomllib.loads(manifest.read_text(encoding="utf-8")).get(
                "lints", {}
            ):
                with manifest.open("a", encoding="utf-8") as stream:
                    stream.write("\n[lints.clippy]\n")
        elif phase in ("add-dep", "remove-dep"):
            package = next(
                d for d in (tree / p["leaf"]).parents if (d / "Cargo.toml").is_file()
            )
            path = package / ("subrosa.toml" if sr else "Cargo.toml")
            section = "deps" if sr else "dependencies"
            if phase == "add-dep":
                (version,) = [
                    r["version"]
                    for r in tomllib.loads(self.original.decode())["package"]
                    if r["name"] == "unicode-ident"
                ]
                history["manifest"] = path.read_bytes()
                with path.open("a", encoding="utf-8") as stream:
                    stream.write(
                        f'\n[{section}.unicode-ident]\nversion = "={version}"\n'
                    )
            else:
                path.write_bytes(history["manifest"])
            history["package"] = tomllib.loads(path.read_text(encoding="utf-8"))[
                "package"
            ]["name"]
        history["current"] = history[phase] = leaf, deep
        return leaf, deep

    def open_copy(self, home):
        """Open a copied store before the timer. On Windows `sr` then sets the access rights of each copied file.
        A new package has no dependency, so this command reads no record of the project."""
        with tempfile.TemporaryDirectory(dir=self.work) as scratch:
            self.run(
                [*self.tool(home, True), "new", "--lib", Path(scratch) / "empty"],
                scratch,
                extra=self.environment(home),
            )

    def formatter(self):
        # rustfmt on standard input needs the edition of the file's package.
        leaf = self.stock / self.p["leaf"]
        manifest = next(
            d / "Cargo.toml" for d in leaf.parents
            if d.is_relative_to(self.stock) and (d / "Cargo.toml").is_file()
        )
        edition = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"].get("edition", "2015")
        if isinstance(edition, dict):
            workspace = tomllib.loads((self.stock / "Cargo.toml").read_text(encoding="utf-8"))
            edition = workspace["workspace"]["package"]["edition"]
        return [self.cargo.with_name("rustfmt" + EXE), "--edition", edition]

    def driver(self, arm, tool, token):
        """Put the whole edit sequence in one measured process tree."""
        sr = arm == "sr"
        tasks = [[*tool[:-2], "fmt", "--stdin", self.p["leaf"]] if sr else self.formatter()]
        for part in ("edit-check", "edit-test"):
            args = build_args(self.p, part, sr, self.jobs, token, self.clippy)
            if arm == "mitts":
                args[1:1] = ["--target-dir", "target"]
            tasks.append([*tool, *args])
        project = {k: self.p[k] for k in ("project", "leaf", "dependency")}
        data = json.dumps([project, tasks], default=str)
        return [sys.executable, "-B", Path(__file__).resolve(), data]

    def run_arm(self, arm, step, folder, group, row):
        phase = step["comparison"]
        resolution = step["group"] in ("resolve", "deps")
        count = CHECKOUTS.get(phase, 1)
        jobs = self.host.jobs // count if phase in REQUESTS else self.jobs
        sr = arm == "sr"
        clean = arm == "clean"
        private = group / arm
        home = private / "home"
        if not home.exists():
            shutil.copytree(
                self.seed / (arm if arm in ("sr", "mitts") else "cargo"),
                home,
                symlinks=True,
            )
            if sr:
                self.open_copy(home)
        env = self.environment(home)
        env["CARGO_NET_OFFLINE"] = "true"
        if phase == "team-release" and sr:
            env.update(
                SUBROSA_REMOTE=self.libraries["team"], SUBROSA_REMOTE_REQUIRED="true"
            )
        if phase.startswith("native-"):
            env["PCRE2_SYS_STATIC"] = "1"
        start = {"tree-2": 1, "tree-edit": 1, "tree-edit-again": 1, "tree-next": 2, "tree-5": 3}.get(phase, 0)
        trees = [private / str(i + start) for i in range(count)]
        tool = self.tool(home, sr)
        if arm in self.host.tools:
            if arm not in self.settings:
                self.settings[arm] = benchmark_tools.start(
                    self.host, arm, home, env, self.services
                )
            env.update(self.settings[arm])
            if arm in ("mbx", "mitts"):
                tool = [self.host.tools[arm]["path"]]
                env["CARGO"] = str(self.cargo)
        # A retry can score one tool while others only prepare a later edit.
        timed = step["score"] and not clean
        dest = (
            folder / arm
            if timed or (clean and phase not in self.ready)
            else private / "prepare" / phase
        )
        if dest.exists():
            dest.rename(dest.with_name(f"{arm}-incomplete-{time.time_ns()}"))
        dest.mkdir(parents=True)
        for tree in trees:
            if not tree.exists():
                self.copy(self.native if sr else self.stock, tree)
        settle_before_edit = phase in REQUESTS or phase == "saved"
        version = f"v{row['nonce']}_"
        if phase == "saved":
            driver = self.driver(arm, tool, version + "0")
        paths = [home, *(private / str(i) / "target" for i in range(start + count))]
        if timed:
            initial = self.host.footprint([path for path in paths if path.exists()])
            if settle_before_edit:
                settle(paths)
        variants = [0] * count if phase == "tree-8-same" else range(count)
        edits = [
            self.edit(tree, phase, version + str(i), sr, row)
            for i, tree in zip(variants, trees, strict=True)
        ]
        saved = time.monotonic_ns()
        args = (
            resolve_args(self.p, phase, sr)
            if resolution
            else build_args(self.p, phase, sr, jobs, edits[0][0], self.clippy)
        )
        if arm == "mitts":
            args[1:1] = ["--target-dir", "target"]
        code = 0
        sample = ["on"]
        if phase == "fail-check":
            code = 1 if sr else 101
            if sr:
                tool = tool[:-2]
            sample = ["diagnostic", code, f"error: {edits[0][0]}"]
        command = [*tool, *args]
        limit = min(86400, step["deadline_seconds"])
        if phase == "saved":
            command = [*driver, dest, saved, limit, edits[0][0], *command]
        if clean:
            for tree in trees:
                if (tree / "target").exists():
                    shutil.rmtree(tree / "target")
        if not timed and count == 1:
            self.run(
                command,
                trees[0],
                seconds=limit,
                extra=env,
                expected=code,
                log=dest / "0.stdout",
            )
        else:
            # Keep the eight clean builds concurrent with one job each. Only the scored arms collect counters.
            if not timed:
                sample = ["off"]
            elif not settle_before_edit:
                settle(paths)
            ready = time.monotonic_ns()
            self.run(
                [
                    self.host.xtask,
                    "lab",
                    "sample",
                    dest,
                    limit,
                    *sample,
                    *paths,
                    "--",
                    *trees,
                    "--",
                    *command,
                ],
                seconds=limit + 300,
                extra=env,
            )
            cost = read(dest / "measurement.json")
            expected = "expected error" if code else "ok"
            if cost["status"] != [expected] * count:
                failed = next(
                    i for i, status in enumerate(cost["status"]) if status != expected
                )
                detail = "".join(
                    (dest / f"{failed}.{name}").read_text(errors="replace")[-1600:]
                    for name in ("stderr", "stdout")
                )
                raise RuntimeError(f"{arm} failed {phase} in tree {failed}\n{detail}")
        if timed:
            retained = self.host.footprint([path for path in paths if path.exists()])
            cost.update(
                read(dest / "allocation.json"),
                initial_bytes=initial,
                retained_bytes=retained,
                growth_bytes=None
                if None in (initial, retained)
                else retained - initial,
                command=list(map(str, command)),
                rebuilt=[],
            )
            if arm in self.host.tools:
                stats = benchmark_tools.evidence(self.host, arm, home, env)
                if stats is not None:
                    save(dest / "cache.json", stats)
                    cost.update(
                        cpu_ns=None, peak_bytes=None, read_bytes=None, write_bytes=None
                    )
            row[arm] = cost
            checking = time.monotonic_ns()
        output = []
        for i, tree in enumerate(trees):
            lock = tree / "Cargo.lock"
            if phase not in ("lock", "update", "add-dep", "remove-dep"):
                require(
                    lock.read_bytes() == self.original,
                    f"{arm} changed the upstream lock",
                )
            if resolution:
                if sr:
                    self.run(
                        [*tool, "export", "--offline", "--locked"],
                        tree,
                        extra=env,
                        log=dest / "export.log",
                    )
                if phase == "update":
                    check_update(
                        self.original, lock.read_bytes(), self.p["unicode_ident"]
                    )
                metadata = self.run(
                    [
                        self.cargo,
                        "metadata",
                        "--offline",
                        "--locked",
                        "--format-version",
                        "1",
                    ],
                    tree,
                    extra=self.environment(self.seed / "cargo"),
                )
                metadata = json.loads(metadata)
                if step["group"] == "deps":
                    package = self.state[tree]["package"]
                    (owner,) = [
                        r
                        for r in metadata["packages"]
                        if r["name"] == package and not r["source"]
                    ]
                    direct = {d["name"] for d in owner["dependencies"]}
                    require(
                        ("unicode-ident" in direct) == (phase == "add-dep"),
                        "Wrong direct dependency",
                    )
                save(dest / "graph.json", graph(metadata, tree, original=True))
                result = graph(metadata, tree)
            else:
                text = (dest / f"{i}.stdout").read_text(encoding="utf-8")
                if (code or phase.endswith("workspace-test")) and (
                    dest / f"{i}.stderr"
                ).exists():
                    text += (dest / f"{i}.stderr").read_text(encoding="utf-8")
                result, rebuilds = inspect_build(
                    self.p,
                    phase,
                    sr,
                    text,
                    tree,
                    *edits[i],
                    private / f"probe-{phase}-{i}",
                    self.rustc,
                    self.host,
                    dest,
                )
                if timed:
                    row[arm]["rebuilt"].append(rebuilds)
            output.append(result)
        if timed and "edit" in row:
            checked = time.monotonic_ns()
            wall = cost["wall_ns"]
            timing = (
                f"{self.p['project']} {phase} {arm} from last write to output check {checked - saved} ns"
                f" (prepare {ready - saved}, command {wall},"
                f" sampling and counters {checking - ready - wall}, check {checked - checking})"
            )
            (dest / "verification.log").write_text(timing + "\n", encoding="utf-8")
            print(timing, flush=True)
        return output

    def phase(self, step, folder, group, nonce):
        name = step["comparison"]
        resolution = step["group"] in ("resolve", "deps")
        file = folder / "result.json"
        resume = name in self.ready and step["score"]
        row = (
            read(file)
            if resume
            else {"step": step, "receipt": self.inputs, "nonce": nonce}
        )
        order = step.get(
            "order", ["cargo", "sr"] if step["first"] == "cargo" else ["sr", "cargo"]
        )
        outputs = {}
        for arm in order if resolution else [*order, "clean"]:
            work = step if arm == "clean" else self.jobs_by_tool[arm].get(name)
            if not work:
                continue
            try:
                for dep in step["prerequisites"]:
                    if (arm, dep) in self.failed:
                        raise RuntimeError(f"{arm} prerequisite {dep} failed")
                outputs[arm] = self.run_arm(arm, work, folder, group, row)
            except (
                OSError,
                ValueError,
                RuntimeError,
                subprocess.SubprocessError,
            ) as exc:
                if arm not in self.host.tools:
                    raise
                self.failed[arm, name] = failure(exc)
            finally:
                if CHECKOUTS.get(name) == 8:
                    self.close_services()
                    if (group / arm).exists():
                        discard(group / arm)
        different = False
        if resolution:
            different = outputs["cargo"] != outputs["sr"]
            require(name == "lock" or not different, "Different locked graphs")
        else:
            reference = outputs.pop("clean")
            for arm, actual in outputs.items():
                try:
                    for i, (expected, result) in enumerate(
                        zip(reference, actual, strict=True)
                    ):
                        require(
                            expected[0] == result[0],
                            f"{arm} diagnostics differ in tree {i}. "
                            f"Expected {str(expected[0])[:800]}, received {str(result[0])[:800]}",
                        )
                        require(
                            expected[1] == result[1],
                            f"{arm} product differs from clean Cargo in tree {i}",
                        )
                except Incorrect as exc:
                    if arm not in self.host.tools:
                        raise
                    self.failed[arm, name] = failure(exc)
        if not step["score"]:
            return
        for arm in self.host.tools:
            if not self.jobs_by_tool[arm].get(name, {}).get("score"):
                continue
            issue = self.failed.get((arm, name))
            if issue:
                print(
                    f"{arm} {name} {issue['status']}. {issue['reason']}",
                    file=sys.stderr,
                )
            else:
                missing = unavailable(row, arm)
                issue = {
                    arm: row[arm],
                    "missing": missing,
                    "status": "missing counters" if missing else "pass",
                }
            save(folder / arm / "comparison.json", dict(issue, arm=arm, nonce=nonce))
            row.pop(arm, None)
        if not resume:
            missing = unavailable(row)
            row["missing"] = missing
            row["status"] = (
                "different graphs"
                if different
                else "missing counters"
                if missing
                else "pass"
            )
            save(file, row)

    def close_services(self):
        self.services.close()
        self.settings.clear()

    def execute(self, prior):
        self.ready = coverage(self.out, self.p)
        if prior:
            self.ready.update(prior[1])
        done = {"cargo": self.ready, "sr": self.ready}
        done.update(
            {name: coverage(self.out, self.p, name) for name in self.host.tools}
        )
        steps = self.p["steps"]
        self.jobs_by_tool = {
            name: pending(steps, ready) for name, ready in done.items()
        }
        todo = pending(steps, set.intersection(*done.values()))
        if not todo and not prior:
            return self.ready
        with self.host.setup():
            self.prepare()
        print(
            f"{self.p['project']} prepared. {max(0, self.host.deadline - time.monotonic()):.1f} run seconds left",
            flush=True,
        )
        if prior:
            require(
                self.host.digest(self.out / "receipt.json") == [prior[0]],
                "Different inputs on the new host",
            )
        roots = {}
        for phase, step in todo.items():
            root = next(iter(step["prerequisites"]), phase)
            roots.setdefault(root, []).append(phase)
        # A restart must reconstruct the same edits even when only one comparator is missing.
        path = self.out / "edits.json"
        if not path.exists():
            seed = time.time_ns()
            # The first checkout of each cold request must see the same source bytes.
            names = (s["comparison"] for s in steps)
            save(
                path,
                {
                    name: seed if name in REQUESTS else seed + i
                    for i, name in enumerate(names)
                },
            )
        nonces = read(path)
        for selected in roots.values():
            with (
                tempfile.TemporaryDirectory(dir=self.work, prefix="w") as trial,
                contextlib.ExitStack() as services,
            ):
                self.services = services
                self.settings.clear()
                group = Path(trial)
                failed = {}
                for phase in selected:
                    step = todo[phase]
                    print(
                        f"{self.p['project']} {phase} "
                        + ("compare" if step["score"] else "prepare"),
                        flush=True,
                    )
                    folder = (
                        self.out / phase
                        if step["score"]
                        else group / ("prepare-" + phase)
                    )
                    if folder.exists() and phase not in self.ready:
                        folder.rename(
                            folder.with_name(f"{phase}-incomplete-{time.time_ns()}")
                        )
                    try:
                        for dep in step["prerequisites"]:
                            if dep in failed:
                                raise RuntimeError(
                                    f"Prerequisite {dep} failed. {failed[dep]}"
                                )
                        saved = group / "snapshot"
                        if phase == "tree-2" and saved.exists():
                            self.close_services()
                            for home in saved.iterdir():
                                target = group / home.name / "home"
                                discard(target)
                                home.rename(target)
                                if home.name == "sr":
                                    self.open_copy(target)
                        self.phase(step, folder, group, nonces[phase])
                    except (
                        OSError,
                        ValueError,
                        RuntimeError,
                        subprocess.SubprocessError,
                    ) as exc:
                        issue = failure(exc)
                        failed[phase] = str(exc)
                        print(f"{phase} {issue['status']}. {exc}", file=sys.stderr)
                        if phase not in self.ready:
                            save(folder / "result.json", dict(issue, step=step))
                    else:
                        # A failed preparation cannot invalidate a result that already passed verification.
                        if (
                            phase == "build"
                            and "leaf" in selected
                            and "tree-2" in selected
                        ):
                            self.close_services()
                            for arm, work in self.jobs_by_tool.items():
                                if "tree-2" in work and (arm, phase) not in self.failed:
                                    snapshot(group / arm / "home", saved / arm)
                    if time.monotonic() >= self.host.deadline:
                        raise TimeoutError("Host deadline reached")
        return self.ready


def developer(data, folder, start, limit, token, *build):
    """Keep the format, diagnostic, selected test and second edit on the same checkout and clock."""
    dest = Path(folder)
    p, tasks = json.loads(data)
    deadline = time.monotonic() + int(limit)

    def mark(name):
        print(
            f"{name} after saved edit {time.monotonic_ns() - int(start)} ns",
            file=sys.stderr,
            flush=True,
        )

    for name, command in zip(
        ("formatted", "edit-check", "edit-test"), tasks, strict=True
    ):
        source = Path(p["leaf"]).read_bytes() if name == "formatted" else None
        with (dest / name).open("wb") as log:
            subprocess.run(
                command,
                input=source,
                stdout=log,
                stderr=None if source is not None else subprocess.STDOUT,
                timeout=deadline - time.monotonic(),
                check=True,
            )
        mark(name)
    apply(p, Path.cwd(), "leaf", token)
    mark("second write")
    subprocess.run(build, timeout=deadline - time.monotonic(), check=True)
    mark("build")


if __name__ == "__main__":
    developer(*sys.argv[1:])
