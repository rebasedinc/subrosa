"""Freeze one selection of public projects, compare each one on this host, and account for every expected result."""
import json
import os
import re
import sys
import tempfile
from datetime import datetime, timezone
from functools import partial
from pathlib import Path

import buck2
import programs
from benchmark_checks import ROOT
from project_report import assigned, batch_size, label, report
from project_worker import CHANNEL, INDEX, XTASK, execute, packages, resolution
from skill import inputs, record

HOSTS = {"linux-x64": "x86_64-unknown-linux-gnu", "linux-arm64": "aarch64-unknown-linux-gnu",
         "windows-x64": "x86_64-pc-windows-msvc", "macos-arm64": "aarch64-apple-darwin"}


def revision(url, ref):
    if re.fullmatch("[0-9a-f]{40}", ref):
        return ref
    refs = ["HEAD"] if ref == "HEAD" else [f"refs/heads/{ref}", f"refs/tags/{ref}", f"refs/tags/{ref}^{{}}"]
    found = dict(line.split()[::-1] for line in execute(["git", "ls-remote", url, *refs], seconds=90).splitlines())
    if ref != "HEAD" and refs[0] in found and refs[1] in found:
        raise ValueError("Branch and tag share a name. Give a full commit.")
    for name in reversed(refs):
        if name in found:
            return found[name]
    raise ValueError(f"Cannot find {ref} in {url}")


def batches(operation, host, count):
    """A batch that fails keeps the results of the others."""
    jobs = []
    for check in ("migration", "resolution", "build") if operation == "all" else (operation,):
        size = batch_size(check)
        # The resolver reads the whole selection in one process.
        for start in range(0, 1 if check == "resolution" else count, size):
            jobs.append({"id": f"{check}-{host}-{start // size}", "operation": check, "platform": host, "start": start})
    return jobs


def plan(operation, selection):
    if operation not in ("migration", "supply-chain", "resolution", "build", "skill", "all"):
        raise ValueError("Select migration, supply-chain, resolution, build, skill or all")
    triple = execute(["rustc", "-vV"]).split("host: ")[1].splitlines()[0]
    host = next(host for host, target in HOSTS.items() if target == triple)
    if os.name == "nt" and operation in ("resolution", "all"):
        raise ValueError("The resolution comparison needs a Unix host")
    data = {"revision": execute(["git", "rev-parse", "HEAD"]), "toolchain": CHANNEL, "selection": selection,
            "date": datetime.now(timezone.utc).isoformat(timespec="seconds"),
            "host": json.loads(execute([XTASK, "lab", "machine"]))}
    if operation == "supply-chain":
        # The CLI uses the release pin in each fresh store. Both Cargo tools need the same Git revision.
        source = (ROOT / "src/source/advisory.rs").read_text(encoding="utf-8")
        commit, = re.findall(r'const REVISION: &str = "([a-f0-9]{40})";', source)
        data["rustsec"] = commit
    workspace = operation in ("migration", "supply-chain")
    git = re.fullmatch(r"(?:github:|https://github.com/)([\w.-]+/[\w.-]+)/?(?:@([\w./-]+))?", selection)
    if selection == "all":
        if operation != "resolution":
            raise ValueError("Use top:N or a crate list for a bounded project check")
        projects = []
    elif git and (workspace or operation in ("build", "skill")):
        owner, repo = git[1].removesuffix(".git").split("/")
        if not all(re.fullmatch(r"[a-zA-Z0-9_-][a-zA-Z0-9_.-]*", part) for part in (owner, repo)):
            raise ValueError("Invalid GitHub repository")
        url = f"https://github.com/{owner}/{repo}.git"
        projects = [f"github:{owner}/{repo} {revision(url, git[2] or 'HEAD')}"]
    elif workspace and (selection.startswith((".", "/", "~")) or Path(selection).is_absolute()):
        data["local"] = str(Path(selection).expanduser().resolve(strict=True))
        projects = [data["local"]]
    elif operation == "skill":
        raise ValueError("Give the skill one repository, such as github:hyperium/hyper@v1.8.1")
    elif selection.startswith("pinned") and not workspace:
        raise ValueError("Only migration and supply-chain read `pinned`. A build takes the same repositories from `list:1/1`")
    else:
        cutoff, *projects = execute([XTASK, "compat", "select", selection], seconds=2100).splitlines()
        data["published"] = cutoff
        if not projects or len(set(projects)) != len(projects):
            raise ValueError("The selector returned an empty or duplicate project list")
    if operation in ("resolution", "all"):
        data["index"] = revision(INDEX, os.environ.get("INDEX", "HEAD"))
    if operation in ("build", "all") and host == "linux-x64" and "published" in data:
        data["buck2"] = f"{programs.version('buck2')} with Reindeer {programs.version('reindeer')}"
    return data | {"projects": projects, "jobs": batches(operation, host, len(projects))}


def prepare(directory):
    """Get Buck2 and Reindeer. A program without a crate must build, so no crate gets an error of this host."""
    for name in ("buck2", "reindeer"):
        programs.install(name, directory)
    run, control = partial(execute, with_status=True), directory / "control"
    buck2.start(run, control, directory)
    result, reason = buck2.build(run, control, directory, os.cpu_count() or 1)
    if result != "works":
        raise ValueError(f"Buck2 builds no program on this host. {reason}")


def main(operation, selection):
    data = plan(operation, selection)
    covered = inputs() if operation == "skill" else None
    base = ROOT / "benchmark_results/projects"
    base.mkdir(parents=True, exist_ok=True)
    out = Path(tempfile.mkdtemp(prefix=label(data) + "_", dir=base))
    with tempfile.TemporaryDirectory() as temp:
        if "buck2" in data:
            prepare(Path(temp))
        for job in data["jobs"]:
            part = Path(temp) / ("part-" + job["id"])
            part.mkdir()
            try:
                if job["operation"] == "resolution":
                    published, crates = resolution(data, part)
                    if crates:
                        # Each tool then builds and tests these crates with its own graph.
                        data["jobs"].append({"id": f"graphs-{job['platform']}-0", "operation": "graphs", "platform": job["platform"],
                                             "projects": crates, "published": published})
                else:
                    packages(data | job | {"programs": temp}, job["operation"], assigned(data, job), part)
            except (OSError, RuntimeError, ValueError) as error:
                print(f"{job['id']} failed. {error}", file=sys.stderr)
        report(data, Path(temp), out)
    if covered:
        record(covered, out)


if __name__ == "__main__":
    main(*sys.argv[1:])
