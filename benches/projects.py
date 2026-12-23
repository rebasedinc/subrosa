"""Freeze one selection for local checks or Actions, then account for every expected result."""
import json
import os
import re
import sys
import tempfile
import uuid
from pathlib import Path

from benchmark_checks import ROOT
from project_report import assigned, batch_size, label, report
from project_worker import CHANNEL, INDEX, XTASK, execute, packages, resolution

HOSTS = {"linux-x64": "x86_64-unknown-linux-gnu", "linux-arm64": "aarch64-unknown-linux-gnu",
         "windows-x64": "x86_64-pc-windows-msvc", "macos-arm64": "aarch64-apple-darwin"}
HOSTED = {"linux-x64": "ubuntu-24.04", "linux-arm64": "ubuntu-24.04-arm",
          "windows-x64": "windows-2025", "macos-arm64": "macos-15"}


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


def matrix(operation, platforms, count, pool=""):
    if pool and (not re.fullmatch("[a-z0-9][a-z0-9-]{0,62}", pool) or pool == "rebased-ci"):
        raise ValueError("PROJECTS_RUNS_ON_ENV must name a separate RunsOn environment for public builds")
    operations = ["migration", "resolution", "build"] if operation == "all" else [operation]
    jobs = []
    for check in operations:
        # The resolver reads all target tables in one Linux process.
        if check == "resolution" and operation == "all":
            hosts = [next((h for h in platforms if h.startswith("linux-")), "linux-arm64")]
        else:
            hosts = platforms
        for host in hosts:
            if host not in HOSTS:
                raise ValueError(f"Unknown platform {host}")
            runner, environment = HOSTED[host], ""
            if check == "resolution":
                # This job parses the public index with the repository's two resolvers. It runs no package code.
                runner, environment = f"subrosa-resolve-{host}", "rebased-ci"
            elif check == "build" and host != "macos-arm64" and pool:
                runner, environment = f"subrosa-projects-{host}", pool
            size = batch_size(check)
            for start in range(0, 1 if check == "resolution" else count, size):
                jobs.append({"id": f"{check}-{host}-{start // size}", "operation": check, "platform": host,
                                 "start": start, "runner": runner, "environment": environment, "triple": HOSTS[host]})
    if not 1 <= len(jobs) <= 256:
        raise ValueError(f"Selection requires {len(jobs)} jobs. Select 1 to 256 jobs.")
    return jobs


def plan(operation, selection, platforms=None):
    if operation not in ("migration", "supply-chain", "resolution", "build", "all"):
        raise ValueError("Select migration, supply-chain, resolution, build or all")
    if platforms is None:
        triple = execute(["rustc", "-vV"]).split("host: ")[1].splitlines()[0]
        hosts = [next(host for host, target in HOSTS.items() if target == triple)]
        if os.name == "nt" and operation in ("resolution", "all"):
            raise ValueError("The resolution comparison needs a Unix host")
    else:
        hosts = list(HOSTS) if platforms == "all" else [name.strip() for name in platforms.split(",")]
        if len(set(hosts)) != len(hosts) or not set(hosts) <= HOSTS.keys():
            raise ValueError("Select distinct platforms from " + ", ".join(HOSTS))
        if operation == "resolution" and not all(h.startswith("linux-") for h in hosts):
            raise ValueError("Select Linux hosts for resolution")
    data = {"revision": execute(["git", "rev-parse", "HEAD"]), "toolchain": CHANNEL, "selection": selection}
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
    elif git and workspace:
        owner, repo = git[1].removesuffix(".git").split("/")
        if not all(re.fullmatch(r"[a-zA-Z0-9_-][a-zA-Z0-9_.-]*", part) for part in (owner, repo)):
            raise ValueError("Invalid GitHub repository")
        url = f"https://github.com/{owner}/{repo}.git"
        data["repository"] = url
        projects = [f"github:{owner}/{repo} {revision(url, git[2] or 'HEAD')}"]
    elif workspace and platforms is None and (
        selection.startswith((".", "/", "~")) or Path(selection).is_absolute()
    ):
        data["local"] = str(Path(selection).expanduser().resolve(strict=True))
        projects = [data["local"]]
    else:
        selector = [XTASK] if platforms is None else ["cargo", "xtask"]
        cutoff, *projects = execute([*selector, "compat", "select", selection], seconds=2100).splitlines()
        data["published"] = cutoff
        if not projects or len(set(projects)) != len(projects):
            raise ValueError("The selector returned an empty or duplicate project list")
    if operation in ("resolution", "all"):
        data["index"] = revision(INDEX, "HEAD")
    pool = os.environ.get("PROJECTS_RUNS_ON_ENV", "") if platforms is not None else ""
    jobs = matrix(operation, hosts, len(projects), pool)
    if platforms is None:
        for job in jobs:
            job["platform"] = hosts[0]
    return data | {"projects": projects, "jobs": jobs}


def worker(plan, job, parts, *, local=False):
    if plan["revision"] != execute(["git", "rev-parse", "HEAD"]) or plan["toolchain"] != CHANNEL:
        raise ValueError("The worker does not match the plan")
    out = parts / ("part-" + job["id"])
    out.mkdir(parents=True)
    if job["operation"] == "resolution":
        resolution(plan, out)
    else:
        packages(plan, job["operation"], assigned(plan, job), out, local=local, hosted=not job["environment"])


def main(action, *args):
    if action == "local":
        data = plan(*args)
        base = ROOT / "benchmark_results/projects"
        base.mkdir(parents=True, exist_ok=True)
        out = Path(tempfile.mkdtemp(prefix=label(data) + "_", dir=base))
        with tempfile.TemporaryDirectory() as temp:
            for job in data["jobs"]:
                try:
                    worker(data, job, Path(temp), local=True)
                except (OSError, RuntimeError, ValueError) as error:
                    print(f"{job['id']} failed. {error}", file=sys.stderr)
            report(data, Path(temp), out)
        return
    if action == "plan":
        data = plan(*args)
        Path("plan.json").write_text(json.dumps(data), encoding="utf-8")
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as stream:
            print("jobs=" + json.dumps(data["jobs"]), file=stream)
            key = uuid.uuid4().hex
            print("key=" + key, file=stream)
            print("artifact=" + label(data) + "_" + key[:12], file=stream)
        return
    data = json.loads(Path("plan.json").read_text(encoding="utf-8"))
    if action == "worker":
        job, = [item for item in data["jobs"] if item["id"] == args[0]]
        worker(data, job, Path("parts"))
    elif action == "report":
        report(data, Path("parts"), Path("report"), actions=True)
    else:
        raise ValueError("Unknown project command")


if __name__ == "__main__":
    main(*sys.argv[1:])
