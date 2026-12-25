"""Write `report.json` for the website, from what the checks of a release left in `target/dist/results`.

The file holds the counts and the differences that a page lists. The page divides and formats. A value that no check
measured is null. The complete rows go beside it, in `resolution.csv.gz` and `builds.jsonl.gz`.
"""
import gzip
import json
import re
import shutil
import sys
from hashlib import sha256
from itertools import groupby
from pathlib import Path

BUILDER = "https://github.com/rebasedinc/subrosa/.github/workflows/ci.yml@refs/heads/main"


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
    return {"index": index, "tools": tools, "tested": {"crates": equal + other, "same": equal}, "cases": []} | same


def builds(rows, versions):
    """Count the crates of each platform and tool. Each repository and each difference has its own row."""
    platforms, differences, projects = {}, [], []
    for (project, platform), group in groupby(rows, key=lambda row: (row["project"], row["platform"])):
        group = {row["tool"]: row for row in group}
        name, version = project.split()[:2]
        row = {"version": version, "platform": platform, "results": {tool: row["result"] for tool, row in group.items()},
               "reason": next((row["reason"] for row in group.values() if row["reason"]), "")[:200]}
        if name.startswith("github:"):
            projects.append({"name": name.removeprefix("github:")} | row)
            continue
        for tool, result in group.items():
            empty = {"version": versions[tool], "works": 0, "needsRule": 0, "fails": 0, "tests": 0}
            count = platforms.setdefault(platform, {}).setdefault(tool, empty)
            count[result["result"]] += 1
            count["tests"] += (result["tests"] or {}).get("passed", 0)
        # Two tools that build a crate can still differ in a test. Without tests of Cargo, the reason only says why none ran.
        if len(set(row["results"].values())) > 1 or (row["reason"] and group["cargo"]["tests"]):
            differences.append({"crate": name} | row)
    return {"platforms": platforms, "differences": differences, "projects": projects, "capabilities": []}


def counts(value, last, path=()):
    """One line for each group of counts. A number in brackets is that of the last release."""
    found = [f"{key} {count:,}" + (f" ({last[key]:,})" if key in last else "") for key, count in value.items() if type(count) is int]
    if found:
        print(f"{' '.join(path)}: {', '.join(found)}")
    for key, inner in value.items():
        if isinstance(inner, dict):
            counts(inner, last.get(key) or {}, (*path, key))


def main(results, archives, out, version, revision, last_version, last_revision, run, checked):
    """`out` can hold the `report.json` of the last release. The new file replaces it."""
    report = {"schema": 1, "version": version, "revision": revision, "previous": {"version": last_version, "revision": last_revision},
              "run": run, "machines": {}}
    out, runs = Path(out), {"resolution": [], "build": [], "graphs": []}
    for path in sorted(Path(results).rglob("projects/*/summary.json")):
        summary = json.loads(path.read_text(encoding="utf-8"))
        name, *more = summary["results"]
        # The check of the imports leaves a summary too, and no page shows it.
        if name.split("-")[0] not in runs:
            continue
        report["machines"][name] = machine(summary["host"])
        source = {"revision": summary["revision"], "date": summary["date"], "machine": name}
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
    report["builds"] = source | {"list": chosen} | builds(rows, {"sr": version, "cargo": summary["host"]["cargo"]})

    report["performance"] = None
    files = [path for path in sorted(Path(archives).rglob("*")) if path.name.endswith((".tar.gz", ".zip"))]
    report["supplyChain"] = {
        "files": [{"name": path.name, "bytes": path.stat().st_size, "sha256": sha256(path.read_bytes()).hexdigest(),
                   "builder": BUILDER} for path in files],
        # The release stops at an advisory, so a report exists only without one.
        "advisories": {"checked": checked, "open": 0}}
    file = out / "report.json"
    last = json.loads(file.read_text(encoding="utf-8")) if file.exists() else {}
    for section in ("resolution", "builds"):
        counts(report[section], last.get(section) or {}, (section,))
    file.write_text(json.dumps(report, separators=(",", ":")) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(*sys.argv[1:])
