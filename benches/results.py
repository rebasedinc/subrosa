"""Write `report.json` for the website, from what the checks of a release left in `target/dist/results`.

The file holds the counts, the ranges and the differences that a page lists. The page divides and formats. A value that no check
measured is null. The complete rows go beside it, in `resolution.csv.gz`, `builds.jsonl.gz` and `format.csv.gz`.
"""
import csv
import gzip
import json
import re
import shutil
import sys
import tarfile
import zipfile
from collections import Counter
from datetime import date
from functools import reduce
from hashlib import sha256
from itertools import groupby
from pathlib import Path
from statistics import median

from project_report import EXCEPTIONS, MIGRATION

BUILDER = "https://github.com/rebasedinc/subrosa/.github/workflows/ci.yml@refs/heads/main"
# Each comparison writes its section to a file with this name, with the samples in its rows.
COMPARISONS = ("format", "editor", "pullRequest", "lint")
TOOLS = ("sr", "cargo", "buck2")


def machine(host):
    """What a page shows of a machine. Linux and Windows give the memory in KiB."""
    return {"name": host["model"], "cpu": host["cpu"], "cores": int(host["cores"]),
            "memory": int(re.search(r"\d+", host["memory"])[0]) * 1024, "os": host["kernel"]}


def resolution(item, graphs):
    tools = {tool: {"version": item["versions"][tool]} | counts for tool, counts in item["tools"].items()}
    index = {key: item["index"][key] for key in ("commit", "date")}
    same = {key: item[key] for key in ("crates", "noDependencies", "against", "popular", "differences")}
    # Of the crates whose graphs differ, how many give the same result of each test with both graphs.
    equal, other = graphs.get("tests equal", 0), graphs.get("tests differ", 0) + graphs.get("cargo works, sr fails", 0)
    return {"index": index, "tools": tools, "tested": {"crates": equal + other, "same": equal}} | same


def builds(rows, versions):
    """Count the crates of each platform and tool. Each repository has its own row, and each difference between Cargo and `sr`. Buck2
    runs no test."""
    platforms, differences, projects = {}, [], []
    for (project, platform), group in groupby(rows, key=lambda row: (row["project"], row["platform"])):
        group = {row["tool"]: row for row in group}
        name, version = project.split()[:2]
        both = group["cargo"], group["sr"]
        row = {"version": version, "platform": platform, "results": {tool: group.get(tool, {}).get("result") for tool in TOOLS},
               "reason": next((row["reason"] for row in both if row["reason"]), "")[:200]}
        if name.startswith("github:"):
            projects.append({"name": name.removeprefix("github:")} | row)
            continue
        tools = platforms.setdefault(platform, dict.fromkeys((*TOOLS, "buck2WithBuildScripts")))
        for tool, result in group.items():
            count = tools[tool] = tools[tool] or {"version": versions[tool], "works": 0, "needsRule": 0, "fails": 0, "unavailable": 0,
                                                  "tests": 0 if tool in ("cargo", "sr") else None}
            count[result["result"]] += 1
            if result["tests"]:
                count["tests"] += result["tests"].get("passed", 0)
        # Two tools that build a crate can still differ in a test. Without tests of Cargo, the reason only says why none ran.
        if len({row["result"] for row in both}) > 1 or (row["reason"] and group["cargo"]["tests"]):
            differences.append({"crate": name} | row)
    return {"platforms": platforms, "differences": differences, "projects": projects}


def spread(metric, samples):
    """The website takes milliseconds and bytes."""
    low, middle, high = (value / (1e6 if metric in ("time", "cpu") else 1) for value in (min(samples), median(samples), max(samples)))
    return {"low": low, "median": middle, "high": high, "runs": len(samples)}


def ranges(machine, rows):
    """The samples of each tool as a range. A tool without samples was not measured. The work of a command decides about a
    release only, so no page shows it."""
    return [{"machine": machine} | {key: spread(row["metric"], value) if type(value) is list else value for key, value in row.items()}
            for row in rows if row["metric"] != "work"]


def latencies(rows):
    """The website takes milliseconds."""
    return [{key: value | {point: value[point] / 1e6 for point in ("p50", "p95")} if type(value) is dict else value for key, value in row.items()}
            for row in rows]


def joined(one, other):
    """The section of two machines. Each one takes some of the projects. So their counts add, and their lists and tables go together."""
    if type(one) is dict:
        return one | other | {key: joined(one[key], other[key]) for key in one.keys() & other.keys()}
    return one + other if type(one) is int or type(one) is list and one != other else one


def formats(section, out):
    """Write each difference to `format.csv.gz`. A page shows 50 of each tool and group, and the option that fails most first."""
    groups, turns = {}, Counter()
    for row in section["differences"]:
        group = row["tool"], row["group"]
        turns[*group, row["project"]] += 1
        groups.setdefault(group, []).append((turns[*group, row["project"]], row))
    with gzip.open(out / "format.csv.gz", "wt", encoding="utf-8", newline="") as stream:
        table = csv.DictWriter(stream, ("project", "file", "line", "tool", "group", "before", "after"))
        table.writeheader()
        table.writerows(section["differences"])
    options = sorted(section["options"].items(), key=lambda option: (-max(option[1].values()), option[0]))
    # The second difference of a project comes after the first one of each other project.
    return section | {"differences": [row for group in groups.values() for _, row in sorted(group, key=lambda item: item[0])[:50]],
                      "options": [{"name": name, "fails": fails} for name, fails in options]}


def changes(section):
    """What the comparison of the layout read, and the texts of `sr fmt` that `cargo fmt` changes."""
    cargo = section["tools"]["cargo"]
    return (section["list"], section["revisions"], cargo["version"]), cargo["groups"]["changes"]


def size(path):
    """The bytes of an archive and of the program in it."""
    name = path.name.removesuffix(".tar.gz").removesuffix(".zip")
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            program = archive.getinfo(f"{name}/sr.exe").file_size
    else:
        with tarfile.open(path) as archive:
            program = archive.getmember(f"{name}/sr").size
    return {"target": name.removeprefix("subrosa-"), "archive": path.stat().st_size, "executable": program}


def performance(runs, files):
    rows = [row for name, run in runs.items() for row in ranges(name, run["rows"])]
    machine, run = next(iter(runs.items()))
    source = {key: run[key] for key in ("revision", "date", "run")}
    return source | {"machine": machine, "rows": rows, "sizes": list(map(size, files))}


def counts(value, last, path=()):
    """One line for each group of counts. A number in brackets is that of the last release."""
    found = [f"{key} {count:,}" + (f" ({last[key]:,})" if key in last else "") for key, count in value.items() if type(count) is int]
    if found:
        print(f"{' '.join(path)}: {', '.join(found)}")
    for key, inner in value.items():
        if isinstance(inner, dict):
            counts(inner, last.get(key) or {}, (*path, key))


def exceptions():
    """Stop a release when an exception has ended. A pass counts for 90 days, so it can outlive the exception that it needed."""
    ended = [f"{entry['project']} on {entry['until']}" for entries in EXCEPTIONS.values() for entry in entries if entry["until"] < date.today()]
    if ended:
        sys.exit(f"These exceptions ended: {', '.join(ended)}. Remove them from benches/exceptions.toml. Then each check runs without them")


def checks(results, address):
    """Keep the run that each job used, even when it passed before this release. Count only the pinned selection."""
    passed = []
    for line in (results / "passes.txt").read_text(encoding="utf-8").splitlines():
        run, completed, job = line.split(" ", 2)
        name, target, *part, key = job.split()
        record = {"name": name, "target": target, "key": key, "date": completed, "run": f"{address}/{run}"}
        if part:
            record["part"] = " ".join(part)
        if name in ("migrate", "audit"):
            folder = results / run / job
            summaries = (json.loads(path.read_text(encoding="utf-8")) for path in folder.rglob("projects/*/summary.json"))
            summary, = (item for item in summaries if item["selection"].split(":")[0] == "pinned")
            result, = summary["results"].values()
            fields = MIGRATION + ("migration_failures",) if name == "migrate" else ("supply_chain_differences",)
            record["counts"] = {field: result[field] for field in ("selected", "completed", *fields)}
            record["revision"] = summary["revision"]
        passed.append(record)
    return passed


def main(results, archives, out, version, revision, last_version, last_revision, address, ci, checked):
    """`results` holds a directory for each run of GitHub, below `address`. The run `ci` built `archives`. `out` can hold the
    `report.json` of the last release. The new file replaces it."""
    report = {"schema": 1, "version": version, "revision": revision, "previous": {"version": last_version, "revision": last_revision},
              "machines": {}}
    results, out, runs = Path(results), Path(out), {"resolution": [], "build": [], "graphs": []}

    report["checks"] = checks(results, address)
    report["exceptions"] = [{"check": check, "project": item["project"], "cause": item["cause"], "until": item["until"].isoformat(),
                             **({"workspace": item["workspace"]} if "workspace" in item else {})}
                            for check, entries in EXCEPTIONS.items() for item in entries]

    def run_of(path):
        return f"{address}/{path.relative_to(results).parts[0]}"

    for path in sorted(results.rglob("projects/*/summary.json")):
        summary = json.loads(path.read_text(encoding="utf-8"))
        name, *more = summary["results"]
        # The records of the jobs already hold the counts of imports and audits.
        if name.split("-")[0] not in runs:
            continue
        report["machines"][name] = machine(summary["host"])
        source = {"revision": summary["revision"], "date": summary["date"], "run": run_of(path), "machine": name}
        for group, item in summary["results"].items():
            runs[group.split("-")[0]].append((source, summary, item, path.parent / group if more else path.parent))
    out.mkdir(parents=True, exist_ok=True)

    (source, _, item, folder), = runs["resolution"]
    report["resolution"] = source | resolution(item, next((graphs["counts"] for *_, graphs, _ in runs["graphs"]), {}))
    shutil.copyfile(folder / "resolution.csv.gz", out / "resolution.csv.gz")

    source, summary, *_ = runs["build"][0]
    rows = [json.loads(line) for *_, folder in runs["build"] for line in (folder / "builds.jsonl").read_text().splitlines()]
    rows.sort(key=lambda row: (row["project"], row["platform"], row["tool"]))
    with gzip.open(out / "builds.jsonl.gz", "wt", encoding="utf-8") as stream:
        stream.writelines(json.dumps(row, separators=(",", ":")) + "\n" for row in rows)
    chosen = [{"name": "The 1,000 crates with the most downloads", "date": summary["published"]}]
    used = next((part["buck2"] for _, part, *_ in runs["build"] if "buck2" in part), None)
    versions = {"sr": version, "cargo": summary["host"]["cargo"], "buck2": used, "buck2WithBuildScripts": used}
    report["builds"] = source | {"list": chosen} | builds(rows, versions)

    speeds = {}
    for path in sorted(results.rglob("speed.json")):
        run = json.loads(path.read_text(encoding="utf-8")) | {"run": run_of(path)}
        # Two machines of one type can share the projects of a platform.
        first = speeds.setdefault(f"speed-{run['platform']}", run)
        if first is not run:
            first["rows"] += run["rows"]
            first["slower"] += run["slower"]
    report["machines"] |= {name: machine(run["host"]) for name, run in speeds.items()}
    files = [path for path in sorted(Path(archives).rglob("*")) if path.name.endswith((".tar.gz", ".zip"))]
    report["performance"] = performance(speeds, files)
    for name in COMPARISONS:
        found = [json.loads(path.read_text(encoding="utf-8")) | {"run": run_of(path)} for path in sorted(results.rglob(f"{name}.json"))]
        for part in found:
            report["machines"][part["machine"]] = machine(part.pop("host"))
            part["rows"] = ranges(part["machine"], part["rows"])
            if name == "editor":
                part["requests"] = latencies(part["requests"])
        report[name] = reduce(joined, found) if found else None
    if report["format"]:
        report["format"] = formats(report["format"] | {"list": chosen}, out)
    report["supplyChain"] = {
        "run": f"{address}/{ci}",
        "files": [{"name": path.name, "bytes": path.stat().st_size, "sha256": sha256(path.read_bytes()).hexdigest(),
                   "builder": BUILDER} for path in files],
        # The release stops at an advisory, so a report exists only without one.
        "advisories": {"checked": checked, "open": 0}}
    file = out / "report.json"
    last = json.loads(file.read_text(encoding="utf-8")) if file.exists() else {}
    for section in ("resolution", "builds", *COMPARISONS):
        counts(report[section] or {}, last.get(section) or {}, (section,))
    for name, run in speeds.items():
        for line in run["slower"]:
            print(f"{name} is slower: {line}")
    file.write_text(json.dumps(report, separators=(",", ":")) + "\n", encoding="utf-8")
    if report["format"] and last.get("format"):
        (inputs, now), (old, before) = map(changes, (report["format"], last["format"]))
        if inputs == old and now > before:
            sys.exit(f"`cargo fmt` changes {now} texts of `sr fmt`, and {before} of the last release")


if __name__ == "__main__":
    exceptions() if sys.argv[1:] == ["exceptions"] else main(*sys.argv[1:])
