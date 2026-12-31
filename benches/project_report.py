"""Validate worker evidence and retain only actionable differences or diagnostics."""
import csv
import gzip
import json
import re
import tomllib
from collections import Counter
from datetime import date
from fnmatch import fnmatchcase
from pathlib import Path

from benchmark_checks import ROOT

SHARD = 1000
TOOLS = ("cargo", "sr")
EXCEPTIONS = tomllib.loads((ROOT / "benches/exceptions.toml").read_text(encoding="utf-8"))
# The checks that build a project with both tools and compare each test.
BUILDS = ("build", "skill", "graphs")
MIGRATION = ("imported", "deterministic", "exported", "equivalent", "policy_preserved", "built")
# How the graph of `sr` compares with the graph of another tool. A copy is each version of a package after its first one.
GROUPS = ("same", "fewerCopies", "otherVersions", "moreCopies", "onlySr", "onlyOther", "neither")
# What a line of `resolution.csv.gz` holds for each tool.
ANSWER = {"sr": ("packages", "copies", "error")} | dict.fromkeys(
    ("cargo", "buck2"), ("packages", "copies", "unused", "group", "older", "reason"))


def verdict(row, items, stages, exceptions, today):
    """Judge each workspace. Only a named exception that has not ended excuses a failure or a missing verdict."""
    project = row["project"].split()[0].removeprefix("github:")
    failed = {item["workspace"] for item in items if not all(item.get(stage) for stage in stages)}
    known = {entry["workspace"]: f"{entry['cause']} Ends {entry['until']}" for entry in exceptions
             if entry["project"] == project and entry["until"] >= today}
    for stage in stages:
        row[stage] = all(item.get(stage, False) for item in items)
    row["unavailable"] = any(item.get("unavailable") and item["workspace"] not in known for item in items)
    row["failed"] = sorted(failed - known.keys())
    row["known"] = {name: cause if name in failed else "Passed. Remove its exception" for name, cause in known.items()}


def losses(row):
    """What Cargo has of a project and `sr` does not: the build, the result of the tests, or each test that passes only with Cargo."""
    if row.get("cargo") != "works":
        return []
    if row["sr"] in ("fails", "timeout"):
        return ["the build"]
    if "tests" in row and "sr" not in row["tests"]:
        return ["each test"]
    return [name.removesuffix(" passed") for issue in row["issues"] for name in issue.get("cargo", ()) if name.endswith(" passed")]


def judged(found, exceptions, today):
    """Split the projects of which `sr` loses something. An exception excuses only the losses that it names, until its last day."""
    failed, known = {}, {}
    for project, lost, reason in found:
        name = project.split()[0].removeprefix("github:")
        current = [entry for entry in exceptions if entry["project"] == name and entry["until"] >= today]
        if all(any(fnmatchcase(loss, text) for entry in current for text in entry["loses"]) for loss in lost):
            known[project] = " ".join(f"{entry['cause']} Ends {entry['until']}." for entry in current)
        else:
            failed[project] = reason
    return {"failed": failed, "known": known}


def cause(issues):
    """The stage, the code and the text of the first error. A change of the graph comes after an error."""
    first = min(issues, key=lambda i: ("error" not in i, i.get("diagnostic", {}).get("severity") == "warning"))
    diagnostic = first.get("diagnostic", {})
    reason = diagnostic.get("message") or first.get("error")
    if "changes" in first:
        reason = "Changed " + ", ".join(sorted({c["field"].split("/")[-1] for c in first["changes"]}))
    return f"{first['stage']} {diagnostic.get('code', '')}".strip() + " · " + reason


def label(plan):
    """Use resolved inputs and a safe, bounded filename on every platform."""
    operations = {job["operation"] for job in plan["jobs"]} - {"graphs"}
    check = next(iter(operations)) if len(operations) == 1 else "comparisons"
    hosts = "+".join(dict.fromkeys(job["platform"] for job in plan["jobs"]))
    items = plan["projects"]
    if len(items) == 1 and items[0].startswith("github:"):
        repo, commit, *_ = items[0].split()
        subject = repo.removeprefix("github:").replace("/", "-")[:64] + "-" + commit[:7]
    elif "local" in plan:
        subject = Path(plan["local"]).name[:64] or "local"
    elif not items:
        subject = "all-non-yanked"
    elif plan["selection"].startswith("pinned"):
        subject = plan["selection"]
    elif plan["selection"].startswith("top:"):
        subject = f"top-{len(items)}"
    else:
        subject = "+".join(item.replace(" ", "-") for item in items[:3])
        if len(items) > 3 or len(subject) > 72:
            subject = f"{len(items)}-crates"
    subject = re.sub(r"[^A-Za-z0-9_.+-]", "-", subject)
    return f"{check}_{subject}_{hosts}_{plan['revision'][:7]}"


def batch_size(operation):
    return 250 if operation in ("migration", "supply-chain") else SHARD


def assigned(plan, job):
    return job["projects"] if "projects" in job else plan["projects"][job["start"]:job["start"] + batch_size(job["operation"])]


def ranks():
    """The place of each of the 1,000 crates with the most downloads."""
    listed = (ROOT / "benches/compat/crates.txt").read_text(encoding="utf-8").splitlines()
    return {line.split()[0]: at for at, line in enumerate(listed) if not line.startswith(("#", "published"))}


def reason(row, tool):
    """The packages that only `sr` or only `tool` holds, or the error of the one without an answer."""
    if "only" in row[tool]:
        return ". ".join(f"Only {side}: {', '.join(items)}" for side, items in row[tool]["only"].items() if items)
    return next((row[side]["error"] for side in (tool, "sr") if "error" in row[side]), "")


def resolution(plan, part, out, examples):
    """Count each root one time for each tool and group. The table holds each root, and the summary the first 50 of a group."""
    run = json.loads((part / "summary.json").read_text(encoding="utf-8"))
    rank = ranks()
    native = Counter(graphs=0, conflicts=0, unsupported=0, timeouts=0, errors=0)
    tools = {tool: Counter(works=0, needsRule=0, fails=0, unusedInLock=0) for tool in ANSWER}
    groups, popular = ({tool: Counter(dict.fromkeys(GROUPS, 0)) for tool in ("cargo", "buck2")} for _ in range(2))
    older, seen, differences, trivial, complete = Counter(cargo=0, buck2=0), set(), [], 0, True
    with ((part / "roots.jsonl").open(encoding="utf-8") as rows,
          gzip.open(out / "resolution.csv.gz", "wt", encoding="utf-8", newline="") as table):
        table = csv.writer(table)
        table.writerow(["crate", "version", *(f"{tool}_{key}" for tool, keys in ANSWER.items() for key in keys)])
        for row in map(json.loads, rows):
            root = row["root"]
            if root in seen or (plan["projects"] and root not in plan["projects"]):
                raise ValueError(f"Duplicate or unexpected resolution root {root}")
            seen.add(root)
            if row["native"] not in native:
                raise ValueError(f"Unknown resolver outcome for {root}")
            native[row["native"]] += 1
            name, version = root.split()
            trivial += row["sr"].get("packages") == 0
            for tool, count in tools.items():
                error = row[tool].get("error")
                complete &= error != "stopped"
                # Cargo alone gives a graph, so the rule of Reindeer is the only cause.
                count["works" if error is None else "needsRule" if tool == "buck2" and "error" not in row["cargo"] else "fails"] += 1
                count["unusedInLock"] += bool(row[tool].get("unused"))
            for tool in groups:
                group = row[tool]["group"]
                row[tool]["reason"] = reason(row, tool)
                groups[tool][group] += 1
                popular[tool][group] += name in rank
                older[tool] += bool(row[tool].get("older"))
                if group not in ("same", "neither"):
                    differences.append((rank.get(name, len(rank)), root, tool, group, row[tool]["reason"]))
            table.writerow([name, version, *(row[tool].get(key) for tool, keys in ANSWER.items() for key in keys)])
    differences.sort()
    shown, first = Counter(), []
    for _, root, tool, group, text in differences:
        shown[tool, group] += 1
        if shown[tool, group] <= 50:
            crate, version = root.split()
            first.append({"crate": crate, "version": version, "against": tool, "group": group, "reason": text[:200]})
    examples.extend(f"{item['crate']} {item['version']} ({item['group']}) {item['reason']}" for item in first[:5])
    lost = [(f"{item['crate']} {item['version']}", ["the graph"], item["reason"]) for item in first
            if (item["against"], item["group"]) == ("cargo", "onlyOther")]
    changed = sum(count for group, count in groups["cargo"].items() if group not in ("same", "neither"))
    return {
        "selected": run["selected"], "completed": len(seen), "complete": complete and len(seen) == run["selected"],
        "counts": {group: count for group, count in groups["cargo"].items() if count},
        "affected": changed + len(run["index"]), "resolution_differences": changed,
        "index": {"commit": plan["index"], "date": run["date"], "differences": run["index"][:50]},
        "versions": run["versions"],
        "crates": len(seen), "noDependencies": trivial, "tools": tools, "native": native,
        "against": {tool: {"groups": groups[tool], "olderLine": older[tool]} for tool in groups},
        "popular": popular, "differences": first,
    } | judged(lost, EXCEPTIONS["comparison"], date.today())


def validate(row, operation):
    project, issues = row["project"], row["issues"]
    if row.get("unavailable"):
        if not issues:
            raise ValueError(f"Missing interruption details for {project}")
        return
    if operation in BUILDS:
        if not re.fullmatch("sha256:[0-9a-f]{64}", row.get("lock", "")):
            raise ValueError(f"Missing or invalid lock digest for {project}")
        for tool in TOOLS:
            if row.get(tool) not in ("works", "fails"):
                raise ValueError(f"Incomplete tool result for {project}")
            error = any(
                issue["stage"] == tool and issue.get("diagnostic", {}).get("severity") == "error" for issue in issues
            )
            if error != (row[tool] == "fails"):
                raise ValueError(f"Inconsistent {tool} error for {project}")
        compared = row["cargo"] == row["sr"] == "works"
        if compared and "tests" not in row and not any(issue["stage"] == "tests" for issue in issues):
            raise ValueError(f"Missing test results for {project}")
    elif operation == "supply-chain":
        if (type(row.get("consistent")) is not bool or (not row["consistent"] and not issues)
                or not row.get("workspaces") or sorted(row["audits"]) != sorted(row["workspaces"])
                or not re.fullmatch("[0-9a-f]{64}", row["snapshot"])):
            raise ValueError(f"Inconsistent audit result for {project}")
        for workspace, checks in row["audits"].items():
            if not re.fullmatch("sha256:[0-9a-f]{64}", checks["lock"]):
                raise ValueError(f"Invalid lock digest for {project}")
            # The audits of Cargo files, before import and after export, both wait when a policy needs a person.
            required = {"registry", "file", "native", "exported-registry"}
            required.update("exported-" + k for k in ("cargo-audit", "cargo-deny") if k in checks)
            if row["consistent"] and (not required <= checks.keys() or ("cargo" in checks) != ("exported" in checks)):
                raise ValueError(f"Missing audit for {project} in {workspace}")
            if row["consistent"] and (any(checks.get(k, checks["native"]) != checks["native"] for k in ("cargo", "exported"))
                                      or checks["registry"] != checks["exported-registry"]):
                raise ValueError(f"Unreported audit difference for {project}")
            for name, check in checks.items():
                if name == "lock":
                    continue
                if (type(check["exit"]) is not int or not 0 <= check["exit"] <= 15
                        or not isinstance(check["findings"], list) or (check["exit"] and not check["findings"])
                        or any(len(f) != 4 or f[3] not in ("error", "warning") for f in check["findings"])):
                    raise ValueError(f"Invalid {name} evidence for {project}")
    else:
        stages = [row.get(key) for key in MIGRATION]
        if (not all(type(value) is bool for value in stages) or stages[:3] != sorted(stages[:3], reverse=True)
                or (not row["exported"] and (row["equivalent"] or row["policy_preserved"] or row["built"]))
                or (not all(stages) and not issues) or not row.get("workspaces")):
            raise ValueError(f"Missing or inconsistent migration result for {project}")


def collect(plan, jobs, parts, out, examples=None):
    operation = jobs[0]["operation"]
    out.mkdir(parents=True, exist_ok=True)
    if examples is None:
        examples = []
    if operation == "resolution":
        return resolution(plan, parts / ("part-" + jobs[0]["id"]), out, examples)

    rows, selected = {}, set()
    for job in jobs:
        path = parts / ("part-" + job["id"]) / "rows.jsonl"
        expected = set(assigned(plan, job))
        selected |= expected
        if not path.is_file():
            continue
        with path.open(encoding="utf-8") as stream:
            for line in stream:
                row = json.loads(line)
                project = row["project"]
                if project in rows or project not in expected:
                    raise ValueError(f"Duplicate or unexpected result for {project}")
                validate(row, operation)
                rows[project] = row
    missing = sorted(selected - rows.keys())
    unavailable = sorted(key for key, row in rows.items() if row.get("unavailable"))
    summary = {"selected": len(selected), "completed": len(rows) - len(unavailable),
                   "complete": not (missing or unavailable)}
    if missing:
        summary["missing"] = missing
    if unavailable:
        summary["unavailable"] = unavailable
    if operation in BUILDS:
        overrides = {p: row["toolchain_files"] for p, row in sorted(rows.items()) if row.get("toolchain_files")}
        if overrides:
            summary["toolchain_overrides"] = overrides
        outcomes = Counter()
        with (out / "builds.jsonl").open("w", encoding="utf-8") as stream:
            for project, row in sorted(rows.items()):
                results = {tool: row.get(tool, "unavailable") for tool in TOOLS}
                errors = {i["stage"]: cause([i]) for i in reversed(row["issues"]) if i.get("diagnostic", {}).get("severity") != "warning"}
                answers = [(tool, result, row.get("tests", {}).get(tool), errors.get(tool) or errors.get("tests"))
                           for tool, result in results.items()]
                answers += [(tool, result, None, reason) for tool, (result, reason) in row.get("buck2", {}).items()]
                for tool, result, tests, reason in answers:
                    print(json.dumps({"project": project, "platform": jobs[0]["platform"], "tool": tool, "result": result,
                                      "tests": tests, "reason": reason, "lock": row.get("lock")}, separators=(",", ":")), file=stream)
                outcomes[", ".join(f"{tool} {result}" for tool, result in results.items())] += 1
                outcomes.update(f"{tool} {result}" for tool, (result, _) in row.get("buck2", {}).items())
                if set(results.values()) == {"works"}:
                    outcomes["tests not compared" if "tests" not in row else "tests differ" if "tests" in errors else "tests equal"] += 1
        summary["counts"] = dict(outcomes)
        summary["cargo_only"] = outcomes["cargo works, sr fails"]
        found = [(project, lost, cause(row["issues"])) for project, row in sorted(rows.items()) if (lost := losses(row))]
        summary |= judged(found, EXCEPTIONS["comparison"], date.today())
        if operation == "skill" and "agent" in row:
            (out / "agent.json").write_text(json.dumps(row.pop("agent"), indent=2) + "\n", encoding="utf-8")
            (out / "migration.patch").write_text(row.pop("patch", "") + "\n", encoding="utf-8")
            if not outcomes["tests equal"]:
                summary["failed"] = {project: cause(row["issues"])}
    elif operation == "supply-chain":
        differences = sum(bool(row.get("failed")) for row in rows.values() if not row.get("unavailable"))
        summary["supply_chain_differences"] = differences
        summary["counts"] = {"consistent": summary["completed"] - differences, "different or blocked": differences}
        inputs = {(row["snapshot"], tuple(row["tools"])) for row in rows.values() if "snapshot" in row}
        if len(inputs) > 1:
            raise ValueError("The batches used different tools or RustSec snapshots")
        if inputs:
            summary["snapshot"], summary["tools"] = inputs.pop()
        with (out / "audits.jsonl").open("w", encoding="utf-8") as stream:
            for project, row in sorted(rows.items()):
                for workspace, checks in sorted(row.get("audits", {}).items()):
                    print(json.dumps(dict(project=project, workspace=workspace, **checks), separators=(",", ":")), file=stream)
    else:
        for stage in MIGRATION:
            summary[stage] = sum(bool(row.get(stage)) for row in rows.values())
        summary["migration_failures"] = sum(bool(row.get("failed")) for row in rows.values())
        with (out / "trees.txt").open("w", encoding="utf-8") as stream:
            for project, row in sorted(rows.items()):
                for workspace, tree in sorted(row.get("trees", {}).items()):
                    print(project, workspace, tree, file=stream)
        roots = {p: r["workspaces"] for p, r in rows.items() if r.get("workspaces") and r["workspaces"] != ["."]}
        if roots:
            summary["workspaces"] = roots
    # Each failure has its cause here, and each exception. The slowest projects set the time of the check.
    for key in ("failed", "known"):
        entries = [(f"{p} {name}", name, row) for p, row in sorted(rows.items()) for name in row.get(key, ())]
        if entries:
            summary[key] = {title: row["known"][name] if key == "known" else
                            cause(next(item["issues"] for item in row["issues"] if item["workspace"] == name))
                            for title, name, row in entries}
    summary["slowest"] = dict(sorted(((p, row.get("seconds", 0)) for p, row in rows.items()), key=lambda i: -i[1])[:10])
    affected = [row for _, row in sorted(rows.items()) if row["issues"]]
    summary["affected"] = len(affected)
    if affected:
        affected.sort(key=lambda row: not (row.get("unavailable") or any(row.get(k) is False for k in (*MIGRATION, "consistent"))
                                          or "fails" in (row.get("sr"), row.get("cargo"))))
        warnings = Counter()
        with (out / "issues.jsonl").open("w", encoding="utf-8") as stream:
            for row in affected:
                entries = row["issues"]
                if operation not in BUILDS:
                    entries = [i for w in entries for i in w.get("issues", [w])]
                for entry in entries:
                    diagnostic = entry.get("diagnostic", {})
                    if diagnostic.get("severity") == "warning":
                        warnings[diagnostic.get("code") or entry["stage"]] += 1
                if entries and len(examples) < 5:
                    examples.append(f"{row['project']} · {cause(entries)}")
                print(json.dumps(row, separators=(",", ":")), file=stream)
        if warnings:
            summary["warnings"] = dict(warnings)
    return summary


def report(plan, parts, out):
    groups = {}
    for job in plan["jobs"]:
        groups.setdefault(job["operation"] + "-" + job["platform"], []).append(job)
    out.mkdir(parents=True, exist_ok=True)
    summaries = {}
    lines = ["# " + label(plan), "", f"Subrosa `{plan['revision']}` · Rust `{plan['toolchain']}`", "",
             "| Check | Completed | Selected | Affected | Warnings | Outcomes |", "|---|---:|---:|---:|---:|---|"]
    details = []
    for group, jobs in groups.items():
        folder = out / group if len(groups) > 1 else out
        examples = []
        try:
            item = collect(plan, jobs, parts, folder, examples)
        except (OSError, EOFError, ValueError, KeyError, TypeError) as error:
            item = {"complete": False, "error": str(error)}
        summaries[group] = item
        counts = item.get("counts", {key: item[key] for key in MIGRATION if key in item})
        text = ", ".join(f"{key} {value}" for key, value in counts.items())
        if not item["complete"]:
            text = "Incomplete. See summary.json"
        warnings = sum(item.get("warnings", {}).values()) if item["complete"] and jobs[0]["operation"] != "resolution" else "—"
        lines.append(f"| {group} | {item.get('completed', 0)} | {item.get('selected', '?')} "
                     f"| {item.get('affected', '?')} | {warnings} | {text} |")
        files = [path.relative_to(out).as_posix() for path in sorted(folder.iterdir())]
        if files:
            item["files"] = files
        if not files and item["complete"]:
            continue
        details.extend(["", "## " + group, ""])
        for example in examples:
            text = " ".join(example.split()).replace("`", "'")
            details.append(f"- `{text if len(text) <= 180 else text[:179] + '…'}`")
        if examples:
            details.append("")
        if "warnings" in item:
            top = Counter(item["warnings"]).most_common(5)
            details.append(f"Warnings ({sum(item['warnings'].values())}) · " + ", ".join(f"{k} × {v}" for k, v in top))
        if files:
            details.append(" · ".join(f"[`{path}`]({path})" for path in files))
    summary = {key: value for key, value in plan.items() if key != "jobs"}
    summary["results"] = summaries
    summary["complete"] = all(item["complete"] for item in summaries.values())
    counters = ("migration_failures", "supply_chain_differences", "resolution_differences", "cargo_only")
    for key in counters:
        if any(key in item for item in summaries.values()):
            summary[key] = sum(item.get(key, 0) for item in summaries.values())
    summary["findings"] = sum(item.get("affected", 0) for item in summaries.values())
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    lines += ["", "Coverage is complete." if summary["complete"] else "**Incomplete.** Check missing inputs and errors in summary.json."]
    if any("migration_failures" in s for s in summaries.values()):
        lines.append("Migration compares two clean imports and exports, policy files and locked Cargo metadata.")
    if "rustsec" in plan:
        lines.append(f"RustSec `{plan['rustsec']}`. Compare decisions in audits.jsonl. Review policy changes in issues.jsonl.")
    if any("cargo_only" in s for s in summaries.values()):
        lines.append("builds.jsonl holds one row for each project and tool. Cargo and `sr` build the same lock and run its tests, but a "
                     "crate of `graphs` has no lock, so each tool uses its own graph. Buck2 runs no test.")
    if "index" in plan:
        lines.append(f"Registry commit `{plan['index']}`. resolution.csv.gz holds a line for each crate.")
    (out / "summary.md").write_text("\n".join(lines + details) + "\n", encoding="utf-8")
    print("\n".join(lines), out, sep="\n")
    failed = [f"{name} · {text}" for item in summaries.values() for name, text in item.get("failed", {}).items()]
    if failed:
        raise ValueError("\n".join(["Failed without an exception in benches/exceptions.toml:", *failed]))
    if not summary["complete"]:
        raise ValueError("Incomplete comparison. Keep the evidence and rerun failed jobs.")
