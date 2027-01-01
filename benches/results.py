"""Keep raw evidence for regression checks. Export only the measurements of the selected release to the website."""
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

import first_test
from project_report import EXCEPTIONS, GROUPS, MIGRATION

BUILDER = "https://github.com/rebasedinc/subrosa/.github/workflows/ci.yml@refs/heads/main"
# Each comparison writes its section to a file with this name, with the samples in its rows.
COMPARISONS = ("format", "editor", "pullRequest", "lint")
TOOLS = ("sr", "cargo", "buck2")


def machine(host):
    """What a page shows of a machine. Linux and Windows give the memory in KiB."""
    memory = int(host["memory_bytes"]) if "memory_bytes" in host else int(re.search(r"\d+", host["memory"])[0]) * 1024
    return {"name": host["model"], "cpu": host["cpu"], "cores": int(host["cores"]), "memory": memory, "os": host["kernel"]}


def resolution(item, graphs):
    tools = {tool: {"version": item["versions"][tool]} | counts for tool, counts in item["tools"].items()}
    index = {key: item["index"][key] for key in ("commit", "date")}
    same = {key: item[key] for key in ("crates", "noDependencies", "against", "popular", "differences", "native")}
    # Of the crates whose graphs differ, how many give the same result of each test with both graphs.
    equal, other = graphs.get("tests equal", 0), graphs.get("tests differ", 0) + graphs.get("cargo works, sr fails", 0)
    return {"index": index, "tools": tools, "tested": {"crates": equal + other, "same": equal}} | same


def builds(rows, versions):
    """Count the crates of each platform and tool. Each repository has its own row, and each difference between Cargo and `sr`. Buck2
    runs no test."""
    platforms, differences, projects = {}, [], []
    for (project, platform), group in groupby(rows, key=lambda row: (row["project"], row["platform"])):
        members = list(group)
        group = {row["tool"]: row for row in members}
        if len(group) != len(members):
            raise ValueError(f"Duplicate build of {project} for {platform}")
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
    """Keep every difference in the private archive. Sample each group for the local summary."""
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


def eligible(version):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", version):
        raise ValueError(f"Expected a stable release version, got {version}")
    return tuple(map(int, version.split("."))) >= (0, 4, 0)


def public(report):
    """Only the release version, fixed labels and numeric measurements leave the signing Mac."""
    def fields(item, keys):
        return {key: item[key] for key in keys}

    result = {"schema": 2, "version": report["version"]}
    resolution = report["resolution"]
    result["resolution"] = None if resolution is None else {
        "crates": resolution["crates"], "noDependencies": resolution["noDependencies"],
        "native": fields(resolution["native"], ("graphs", "conflicts", "unsupported", "timeouts", "errors")),
        "cargo": fields(resolution["against"]["cargo"]["groups"], GROUPS),
        "reindeer": fields(resolution["against"]["buck2"]["groups"], GROUPS),
    }
    builds = report["builds"]
    result["builds"] = None
    if builds:
        platforms = {}
        for name, counts in builds["platforms"].items():
            sr, cargo = counts["sr"], counts["cargo"]
            misses = sum(row["platform"] == name and row["results"]["cargo"] == "works" and row["results"]["sr"] != "works"
                         for row in builds["differences"])
            platforms[name] = {
                "selected": sum(sr[key] for key in ("works", "fails", "unavailable", "needsRule")),
                "sr": sr["works"], "cargo": cargo["works"], "both": cargo["works"] - misses,
                "unavailable": sr["unavailable"],
            }
            for tool in ("buck2", "buck2WithBuildScripts"):
                if counts[tool]:
                    platforms[name][tool] = fields(counts[tool], ("works", "needsRule", "fails", "unavailable"))
        result["builds"] = platforms

    for section, tools in (("performance", ("current", "cargo")), ("pullRequest", ("sr", "cargo", "sccache", "nextest")),
                           ("format", ("sr", "cargo")), ("editor", ("sr", "rustAnalyzer", "rustGlancer"))):
        item = report[section]
        result[section] = None
        if item is None:
            continue
        rows = []
        for row in item["rows"]:
            values = {key: fields(row[key], ("low", "median", "high", "runs")) if row.get(key) else None for key in tools}
            if any(values.values()):
                rows.append(fields(row, ("machine", "project", "workflow", "metric")) | values)
        result[section] = {"rows": rows}
        if section == "format":
            result[section].update(files=item["files"], same=item["same"])
        if section == "editor":
            result[section]["machine"] = item["machine"]
            result[section]["requests"] = [
                fields(row, ("project", "request")) | {
                    key: fields(row[key], ("p50", "p95", "count")) if row.get(key) else None for key in tools}
                for row in item["requests"]]
    machines = {row["machine"] for key in ("performance", "pullRequest", "format", "editor")
                if result[key] for row in result[key]["rows"]}
    if result["editor"]:
        machines.add(result["editor"]["machine"])
    result["machines"] = {key: fields(report["machines"][key], ("cores", "memory")) for key in sorted(machines)}
    return result


def main(results, archives, out, version, revision, last_version, last_revision, address, ci, checked):
    """Keep regression evidence locally. Publish a summary only after checking every contributing input."""
    results, out, runs = Path(results), Path(out), {"resolution": [], "build": [], "graphs": []}
    out.mkdir(parents=True, exist_ok=True)
    file = out / "report.json"
    file.unlink(missing_ok=True)
    if not eligible(version):
        raise ValueError("Public results start at v0.4.0")

    def measured(path):
        item = json.loads(path.read_text(encoding="utf-8"))
        if item["revision"] != revision:
            raise ValueError(f"Measurement from another revision: {path}")
        return item

    report = {"version": version, "revision": revision, "previous": {"version": last_version, "revision": last_revision},
              "machines": {}}
    report["checks"] = checks(results, address)
    report["exceptions"] = [{"check": check, "project": item["project"], "cause": item["cause"], "until": item["until"].isoformat(),
                             **({"workspace": item["workspace"]} if "workspace" in item else {})}
                            for check, entries in EXCEPTIONS.items() for item in entries]

    for job in report["checks"]:
        expected = {"resolve": "summary.json", "builds": "summary.json", "benchmark": "speed.json",
                    "format": "format.json", "editor": "editor.json", "pull-request": "pullRequest.json"}.get(job["name"])
        if expected:
            name = " ".join(filter(None, (job["name"], job["target"], job.get("part"), job["key"])))
            folder = results / job["run"].split("/")[-1] / name
            if not any(folder.rglob(expected)):
                raise ValueError(f"Missing {expected} for {name}")

    def run_of(path):
        return f"{address}/{path.relative_to(results).parts[0]}"

    for path in sorted(results.rglob("projects/*/summary.json")):
        summary = json.loads(path.read_text(encoding="utf-8"))
        name, *more = summary["results"]
        # The records of the jobs already hold the counts of imports and audits.
        if name.split("-")[0] not in runs:
            continue
        report["machines"][name] = machine(summary["host"])
        if summary["revision"] != revision:
            raise ValueError(f"Measurement from another revision: {path}")
        source = {"revision": summary["revision"], "date": summary["date"], "run": run_of(path), "machine": name}
        for group, item in summary["results"].items():
            runs[group.split("-")[0]].append((source, summary, item, path.parent / group if more else path.parent))
    report["resolution"] = report["builds"] = None
    if runs["resolution"]:
        (source, _, item, folder), = runs["resolution"]
        report["resolution"] = source | resolution(item, next((graphs["counts"] for *_, graphs, _ in runs["graphs"]), {}))
        shutil.copyfile(folder / "resolution.csv.gz", out / "resolution.csv.gz")

    if runs["build"]:
        source, summary, *_ = runs["build"][0]
        if any(part["published"] != summary["published"] for _, part, *_ in runs["build"]):
            raise ValueError("Build partitions use different crate lists")
        rows = [json.loads(line) for *_, folder in runs["build"] for line in (folder / "builds.jsonl").read_text().splitlines()]
        rows.sort(key=lambda row: (row["project"], row["platform"], row["tool"]))
        with gzip.open(out / "builds.jsonl.gz", "wt", encoding="utf-8") as stream:
            stream.writelines(json.dumps(row, separators=(",", ":")) + "\n" for row in rows)
        used = next((part["buck2"] for _, part, *_ in runs["build"] if "buck2" in part), None)
        versions = {"sr": version, "cargo": summary["host"]["cargo"], "buck2": used, "buck2WithBuildScripts": used}
        report["builds"] = source | {"list": summary["published"]} | builds(rows, versions)

    speeds = {}
    for path in sorted(results.rglob("speed.json")):
        run = measured(path) | {"run": run_of(path)}
        if any(row["workflow"] in first_test.WORKFLOWS.values() for row in run["rows"]):
            raise ValueError("An imported benchmark cannot supply the first test")
        # Two machines of one type can share the projects of a platform.
        first = speeds.setdefault(f"speed-{run['platform']}", run)
        if first is not run:
            first["rows"] += run["rows"]
            first["slower"] += run["slower"]
    report["machines"] |= {name: machine(run["host"]) for name, run in speeds.items()}
    files = [path for path in sorted(Path(archives).rglob("*")) if path.name.endswith((".tar.gz", ".zip"))]
    report["performance"] = performance(speeds, files) if speeds else None
    for name in COMPARISONS:
        found = [measured(path) | {"run": run_of(path)} for path in sorted(results.rglob(f"{name}.json"))]
        for part in found:
            report["machines"][part["machine"]] = machine(part.pop("host"))
            part["rows"] = ranges(part["machine"], part["rows"])
            if name == "editor":
                part["requests"] = latencies(part["requests"])
        if name == "format" and any(part["tools"]["sr"]["version"] != version for part in found):
            raise ValueError("Formatter binary does not match the release")
        report[name] = reduce(joined, found) if found else None
    if report["format"]:
        report["format"] = formats(report["format"], out)
    report["supplyChain"] = {
        "run": f"{address}/{ci}",
        "files": [{"name": path.name, "bytes": path.stat().st_size, "sha256": sha256(path.read_bytes()).hexdigest(),
                   "builder": BUILDER} for path in files],
        # The release stops at an advisory, so a report exists only without one.
        "advisories": {"checked": checked, "open": 0}}
    trial = first_test.evidence(revision)
    if trial.is_dir():
        receipt = json.loads((trial / "binaries.json").read_text(encoding="utf-8"))["candidate"]
        if (receipt["revision"] != revision or receipt["version"] != f"subrosa {version} ({revision})"
                or not any(item["name"] == receipt["archive"] and "sha256:" + item["sha256"] == receipt["archive_sha256"]
                           for item in report["supplyChain"]["files"])):
            raise ValueError("First test does not match the release archive")
        name = "first-test-macos"
        report["machines"][name] = machine(json.loads((trial / "host-run.json").read_text(encoding="utf-8")))
        if report["performance"] is None:
            report["performance"] = {"rows": []}
        report["performance"]["rows"] += ranges(name, first_test.rows(trial))

    last = {}
    if eligible(last_version):
        prior = out / "previous.json"
        last = json.loads(prior.read_text(encoding="utf-8"))
        if last["version"] != last_version or last["revision"] != last_revision:
            raise ValueError("The previous regression control does not match the official release")
    for section in ("resolution", "builds", *COMPARISONS):
        counts(report[section] or {}, last.get(section) or {}, (section,))
    for name, run in speeds.items():
        for line in run["slower"]:
            print(f"{name} is slower: {line}")
    if report["format"] and last.get("format"):
        (inputs, now), (old, before) = map(changes, (report["format"], last["format"]))
        if inputs == old and now > before:
            sys.exit(f"`cargo fmt` changes {now} texts of `sr fmt`, and {before} of the last release")

    (out / "evidence.json").write_text(json.dumps(report, separators=(",", ":")) + "\n", encoding="utf-8")
    text = json.dumps(public(report), separators=(",", ":"), allow_nan=False)
    # Reject metadata even when it appears in a project or workflow label.
    for label in re.findall(r'"([^"]*)"', text):
        if re.search(r"\b(?:[0-9]{4}-[0-9]{2}-[0-9]{2}|[a-f0-9]{7,64})\b|[\\/]", label, re.I):
            raise ValueError("Unexpected source identifier in release data")
    file.write_text(text + "\n", encoding="utf-8")


if __name__ == "__main__":
    if sys.argv[1:] == ["exceptions"]:
        exceptions()
    else:
        _, _, output, _, current, previous, before, *_ = sys.argv[1:]
        folder = Path.home() / ".local/state/subrosa/qualification/releases"
        folder.mkdir(parents=True, exist_ok=True)
        if eligible(previous):
            Path(output).mkdir(parents=True, exist_ok=True)
            shutil.copyfile(folder / f"{before}.json", Path(output) / "previous.json")
        main(*sys.argv[1:])
        shutil.copyfile(Path(output) / "evidence.json", folder / f"{current}.json")
