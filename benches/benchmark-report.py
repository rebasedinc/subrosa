"""Write the tables and the page of the comparisons of one host."""

import csv
import re
import sys
from collections import Counter
from html import escape
from pathlib import Path

sys.dont_write_bytecode = True
from benchmark import COUNTERS, comparison, coverage, read, require

LABELS = {
    "linux-x64": "Linux x64",
    "linux-arm64": "Linux Arm64",
    "windows-x64": "Windows x64",
    "macos-arm64": "macOS Arm64",
}
METRICS = ("wall_ns", *COUNTERS, "growth_bytes")
ORDER = (
    "cold",
    "edits",
    "trees",
    "resolve",
    "warm",
    "session",
    "agents",
    "feedback",
    "workspace",
    "deps",
    "native",
    "team",
)
NAMES = {
    "cargo": "Cargo",
    "sccache": "Cargo + sccache",
    "kache": "Cargo + Kache",
    "mbx": "MBX",
    "mitts": "Mitts",
}
VALID = ("pass", "missing counters")
LABEL = {
    "cpu_ns": "CPU",
    "peak_bytes": "Peak memory",
    "read_bytes": "Bytes read",
    "write_bytes": "Bytes written",
    "initial_bytes": "Initial storage",
    "workspace_peak_bytes": "Workspace peak",
    "retained_bytes": "Retained storage",
    "growth_bytes": "Growth",
    "diagnostic_ns": "First error",
}


def verdict(a, b, lower="faster", higher="slower"):
    if a is None or b is None:
        return "unavailable"
    if a == 0:
        return "from zero" if b else "both zero"
    return "tie" if 10 * abs(b - a) <= a else lower if b < a else higher


def target(phase, a, b):
    if phase in ("leaf", "deep", "tree-edit", "tree-edit-again"):
        return "parity missed" if b > a else "parity met"
    return "slower tie" if a < b and verdict(a, b) == "tie" else ""


def difference(row, metric):
    def value(side):
        if metric.startswith("client_"):
            return row[side]["client_ns"][int(metric.split("_")[1]) - 1]
        return row[side].get(metric)

    a, b = value(row.get("baseline", "cargo")), value("sr")
    if a is None or b is None:
        return a, b, None, None
    return a, b, b - a, 100 * (b - a) / a if a > 0 else None


def collect(folder):
    plan = read(folder / "plan.json")
    host = plan["host"]
    rows = []
    run = (
        read(folder / "host-run.json") if (folder / "host-run.json").exists() else None
    )
    require(host in LABELS, f"Unknown host in {folder}")
    if run:
        require(
            re.fullmatch("[a-f0-9]{40}", run["driver"])
            and re.fullmatch("[a-f0-9]{40}", run["source"])
            and re.fullmatch("sha256:[0-9a-f]{64}", run["driver_sha256"])
            and run["jobs"] == plan["jobs"]
            and run["host"] == host
            and run["machine"] == read(folder / "host.json")
            and run["candidate"] == read(folder / "binaries.json")["candidate"]
            and run["candidate"]["revision"] == run["source"]
            and f"({run['source']})" in run["candidate"]["version"]
            and all(
                re.fullmatch("sha256:[0-9a-f]{64}", run["candidate"][key])
                for key in ("exe_sha256", "archive_sha256")
            ),
            f"Mismatched {host} receipt",
        )
    tools = ["cargo", *plan.get("against", [])]
    if run:
        require(
            set(tools[1:]) == set(run["machine"].get("comparators", {})),
            "Wrong comparison tools",
        )
    for p in plan["projects"]:
        out = folder / p["project"]
        complete = {tool: coverage(out, p, tool) for tool in tools}
        require(run or not any(complete.values()), f"No host receipt for {out}")
        setup = read(out / "setup-ns.json") if (out / "setup-ns.json").exists() else {}
        for step in p["steps"]:
            if not step["score"]:
                continue
            name = step["comparison"]
            result = out / name / "result.json"
            if result.exists():
                source = read(result)
                require(source["step"] == step, f"Wrong inventory in {result}")
            elif (out / "failure.json").exists():
                source = read(out / "failure.json")
            elif (folder / "failure.json").exists() and not run:
                source = read(folder / "failure.json")
            else:
                source = {"status": "unfinished"}
            for tool in tools:
                row = (
                    comparison(result.parent, source, tool)
                    if result.exists()
                    else source.copy()
                )
                row.update(
                    host=host,
                    project=p["project"],
                    step=step,
                    baseline=tool,
                    setup=setup,
                )
                if row["status"] in VALID:
                    a, b = row[tool], row["sr"]
                    require(
                        name in complete[tool],
                        f"No accepted measurements for {tool} {name}",
                    )
                    for method, value in (
                        ("cpu_counter", "cpu_ns"),
                        ("memory", "peak_bytes"),
                        ("io_method", "read_bytes"),
                        ("io_method", "write_bytes"),
                        ("disk_interval_ns", "workspace_peak_bytes"),
                        ("sample_interval_ns", "peak_bytes"),
                    ):
                        if None not in (a[value], b[value]):
                            require(
                                a.get(method) == b.get(method),
                                f"Mixed {method} for {name}",
                            )
                    row["verdict"] = verdict(a["wall_ns"], b["wall_ns"])
                    row["target"] = (
                        target(name, a["wall_ns"], b["wall_ns"])
                        if tool == "cargo"
                        else ""
                    )
                    row["resources"] = {
                        key: verdict(a[key], b[key], "lower", "higher")
                        for key in COUNTERS
                        if key != "initial_bytes"
                    }
                    row["limits"] = (
                        ", ".join(
                            f"{LABEL[key]} {result}"
                            for key, result in row["resources"].items()
                            if result in ("higher", "from zero", "unavailable")
                        )
                        or "within target"
                    )
                rows.append(row)
    return rows


def metrics(row):
    yield from METRICS
    if row["step"]["comparison"] == "fail-check":
        yield "diagnostic_ns"
    if row["step"]["comparison"] == "tree-8":
        for i in range(8):
            yield f"client_{i + 1}_ns"


def exports(dest, rows):
    with (
        (dest / "commands.csv").open("w", newline="", encoding="utf-8") as commands,
        (dest / "metrics.csv").open("w", newline="", encoding="utf-8") as data,
    ):
        command, values = csv.writer(commands), csv.writer(data)
        keys = ["host", "project", "group", "comparison", "baseline", "status"]
        command.writerow([*keys, "reason", "reproduce"])
        values.writerow(
            [
                *keys,
                "metric",
                "baseline_value",
                "subrosa_value",
                "delta",
                "change_pct",
                "candidate",
                "driver",
                "compiler",
                "jobs",
                "baseline_version",
                "cpu_method",
                "memory_method",
                "memory_interval_ns",
                "io_method",
                "disk_interval_ns",
                "reproduce",
            ]
        )
        for r in rows:
            s, tool = r["step"], r["baseline"]
            identity = [
                r["host"],
                r["project"],
                s["group"],
                s["comparison"],
                tool,
                r["status"],
            ]
            command.writerow(
                [
                    *identity,
                    r.get("reason", ", ".join(r.get("missing", []))),
                    s["reproduce"],
                ]
            )
            if r["status"] not in VALID:
                continue
            receipt = r["receipt"]
            run = receipt["host"]
            version = (
                receipt["cargo"].strip()
                if tool == "cargo"
                else run["machine"]["comparators"][tool]["version"]
            )
            sample = r["sr"]
            for metric in metrics(r):
                values.writerow(
                    [
                        *identity,
                        metric,
                        *difference(r, metric),
                        run["source"],
                        run["driver"],
                        receipt["scope"]["compiler"],
                        receipt["jobs"],
                        version,
                        sample["cpu_counter"],
                        sample["memory"],
                        sample.get("sample_interval_ns"),
                        sample["io_method"],
                        sample["disk_interval_ns"],
                        s["reproduce"],
                    ]
                )


def display(value, key):
    if value is None:
        return "—"
    if key.endswith("_ns"):
        return (
            f"{value / 1e9:,.3f} s" if abs(value) >= 1e9 else f"{value / 1e6:,.3f} ms"
        )
    return f"{value / 2**20:,.2f} MiB" if abs(value) >= 2**20 else f"{value:,} B"


def page(dest, rows, summary):
    """One offline file for sharing. Include no environment, absolute paths, logs or raw error messages."""

    def table(row, key):
        a, b, change, rate = difference(row, key)
        percent = "" if rate is None else f" ({rate:+.1f}%)"
        sign = "+" if change and change > 0 else ""
        color = ""
        if change and verdict(a, b) != "tie":
            color = "loss" if change > 0 else "gain"
        return (
            f'<td>{display(a, key)}<td>{display(b, key)}<td class="{color}">'
            f"{sign}{display(change, key)}{percent}"
        )

    with (dest / "report.html").open("w", encoding="utf-8") as stream:

        def line(content):
            print(content, file=stream)

        line("""<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1">
<link rel="icon" href="data:,"><title>Subrosa benchmark results</title><style>
body{font:15px/1.5 system-ui;color:#182825;background:#f8faf8;margin:4vw auto;padding:0 3vw;max-width:1150px}
h1{font-size:2.2rem;margin:0}h2{margin-top:2rem}b,summary{font-weight:600}table{border-collapse:collapse;width:100%}
th,td{padding:10px 12px;border-bottom:1px solid #dbe2de;text-align:right;font-variant-numeric:tabular-nums;white-space:nowrap}
.sample>td:last-child{white-space:normal;text-align:left}
th{background:#203731;color:white}td:first-child,th:first-child{text-align:left}details table{font-size:13px}details td,details th{padding:6px}details[open]{width:min(500px,78vw);white-space:normal}
.loss{color:#a23c1f}.gain{color:#026746}summary{cursor:pointer}code{user-select:all;overflow-wrap:anywhere;display:block;margin:8px 0}details{max-width:520px}
div{overflow:auto}small{display:block;color:#48615b}input{font:inherit;padding:.55em;border:1px solid #708780;border-radius:4px}
@media print{input,label{display:none}body{font-size:10px}div{overflow:visible}}
</style><main><small>SUBROSA / RUST LAB</small><h1>Build and test costs</h1>""")
        line(f"<p><b>{summary}</b></p>")
        line(
            "<p>Each comparison measures each tool once. A positive change means Subrosa used more. "
            "Differences through 10% count as ties. A dash marks unavailable data.</p>"
        )
        line(
            "<p>Resource targets flag increases above 10%, increases from zero and missing readings. "
            "Cold commands start with sources ready. Expand a row for measurements and the reproduction command.</p>"
        )
        if any(r["baseline"] in ("sccache", "kache") for r in rows):
            line(
                "<p>The private cache services run outside the client process tree. "
                "Their comparisons omit CPU, memory and disk traffic. Shared Subrosa times appear once per baseline.</p>"
            )
        if any(r["step"]["comparison"] == "fail-check" for r in rows):
            line(
                "<p>Expand the failure row for the time to the first error. The main table shows time to exit.</p>"
            )
        if any(r["project"] == "bun" for r in rows):
            line("<p>Bun covers the Rust libraries only.</p>")
        facts = {}
        for r in rows:
            if r["status"] in VALID:
                rec = r["receipt"]
                host = rec["host"]
                tools = host["machine"].get("comparators", {})
                facts[r["host"], r["project"]] = (
                    f"{host['machine']['cpu']} · {rec['jobs']} jobs · "
                    f"{rec['scope']['compiler']} · {rec['scope']['revision'][:12]} · Subrosa {host['source'][:12]} · "
                    f"driver {host['driver'][:12]} · {rec['cargo'].strip()}"
                    + "".join(f" · {v['version']}" for v in tools.values())
                )
        for (host, project), fact in facts.items():
            line(
                f"<p><b>{escape(project)} / {LABELS[host]}</b><small>{escape(fact)}</small></p>"
            )
        totals = session_times(rows)
        if totals:
            line(
                "<h2>Time spent waiting after edits</h2><p>Sum of the seven build commands after writes and Git switches. "
                "The first build and verification are outside this total.</p><div><table>"
                "<tr><th>Project / host<th>Baseline<th>Baseline time<th>Subrosa<th>Change"
            )
            for label, key, combined in totals:
                line(
                    f"<tr><td>{escape(label)}<td>{NAMES[key]}{table(combined, 'wall_ns')}"
                )
            line("</table></div><br>")
        line(
            '<label>Filter results <input type=search placeholder="Project, tool or resource"></label>'
        )
        for group in ORDER:
            subset = [r for r in rows if r["step"]["group"] == group]
            if not subset:
                continue
            line(
                f"<section><h2>{group.capitalize()}</h2><div><table><thead><tr><th>Project / comparison"
                "<th>Baseline<th>Baseline time<th>Subrosa<th>Change<th>Time result<th>Resource targets</tr></thead><tbody>"
            )
            for r in sorted(subset, key=loss, reverse=True):
                s, tool = r["step"], r["baseline"]
                title = f"{r['project']} · {s['comparison']}"
                search = " ".join(
                    [
                        title,
                        r["host"],
                        LABELS[r["host"]],
                        group,
                        NAMES[tool],
                        r.get("verdict", ""),
                        r.get("limits", ""),
                        r["status"],
                    ]
                )
                line(
                    f'<tr class="sample" data-search="{escape(search.lower())}"><td><details><summary>{escape(title)}</summary>'
                    f"<small>{LABELS[r['host']]} · {escape(r['status'])}</small><code>{escape(s['reproduce'])}</code>"
                )
                valid = r["status"] in VALID
                if valid:
                    line(
                        "<div><table><tr><th>Resource<th>Baseline<th>Subrosa<th>Change<th>Result"
                    )
                    for key in metrics(r):
                        if key != "wall_ns":
                            label = LABEL.get(
                                key,
                                key.removesuffix("_ns").replace("_", " ").capitalize(),
                            )
                            line(
                                f"<tr><td>{label}{table(r, key)}<td>{r['resources'].get(key, '')}"
                            )
                    b = r["sr"]
                    line("</table></div>")
                    units = Counter(unit for client in b["rebuilt"] for unit in client)
                    if units:
                        names = ", ".join(name for name, _ in units.most_common(8))
                        line(
                            f"<small>Subrosa ran {units.total()} actions · {escape(names)}"
                            f"{' …' if len(units) > 8 else ''}</small>"
                        )
                    line(
                        f"<small>Memory {escape(b['memory'])} · I/O {escape(b['io_method'])} · "
                        f"Workspace sample every {b['disk_interval_ns'] / 1e9:g} s</small>"
                    )
                line(f"</details><small>{LABELS[r['host']]}</small><td>{NAMES[tool]}")
                if valid:
                    line(
                        table(r, "wall_ns")
                        + f"<td>{r['verdict']}<small>{r['target']}</small><td>{r['limits']}"
                    )
                else:
                    line(f"<td colspan=3>—<td>{escape(r['status'])}<td>—")
            line("</tbody></table></div></section>")
        line("<h2>Setup outside the timer</h2>")
        for label, text in setup_costs(rows).items():
            line(f"<p>{escape(label)} · {escape(text)}</p>")
        line("""</main><script>
document.querySelector('input').oninput = event => {
  const words = event.target.value.toLowerCase().trim().split(/\\s+/)
  for (const section of document.querySelectorAll('section')) {
    for (const row of section.querySelectorAll('.sample')) {
      const text = row.dataset.search
      row.hidden = !words.every(word => text.includes(word))
    }
    section.hidden = !section.querySelector('.sample:not([hidden])')
  }
}
</script></html>""")


def session_times(rows):
    phases = {
        "leaf",
        "deep",
        "edit-again",
        "undo",
        "redo",
        "switch-away",
        "switch-back",
    }
    series = {}
    for row in rows:
        name = row["step"]["comparison"]
        if row["status"] in VALID and name in phases:
            key = (row["project"], row["host"], row["baseline"])
            series.setdefault(key, {})[name] = row
    totals = []
    for (project, host, tool), data in series.items():
        if data.keys() == phases:
            total = {
                side: {"wall_ns": sum(row[side]["wall_ns"] for row in data.values())}
                for side in (tool, "sr")
            }
            totals.append(
                (f"{project} / {LABELS[host]}", tool, dict(total, baseline=tool))
            )
    return totals


def setup_costs(rows):
    return {
        f"{r['host']} / {r['project']}": " · ".join(
            f"{k} {display(v, 'wall_ns')}" for k, v in r["setup"].items()
        )
        for r in rows
        if r["setup"]
    }


def loss(row):
    return difference(row, "wall_ns")[2] if row["status"] in VALID else float("-inf")


def tables(dest, rows):
    valid = [r for r in rows if r["status"] in VALID]
    complete = sum(r["status"] == "pass" for r in rows)
    summary = (
        f"{len(valid)}/{len(rows)} requested pairs passed verification. "
        f"{complete}/{len(rows)} have all counters."
    )
    exports(dest, rows)
    page(dest, rows, summary)
    with (dest / "report.md").open("w", encoding="utf-8") as stream:

        def line(text=""):
            print(text, file=stream)

        line("# Coverage\n")
        line(summary)
        line(
            "\nEach pair gives one observation. Cold commands start with sources ready."
        )
        line(
            "Each cell shows baseline, Subrosa, absolute change and percentage change from the baseline."
        )
        line(
            "Time uses nanoseconds. Storage uses bytes. A dash means unavailable. Ties include both 10% boundaries."
        )
        line(
            "Resource targets flag increases above 10%, increases from zero and missing readings."
        )
        line(
            "\n[Browse](report.html) · [Command status and reasons](commands.csv) · [Raw metrics](metrics.csv)\n"
        )
        line(
            "The metrics file gives each concurrent exit time. The table gives the last exit.\n"
        )
        line(
            "Build times exclude the extra commands of the hd-lang workflow. Bun covers only Rust libraries."
        )
        if any(r["baseline"] in ("sccache", "kache") for r in rows):
            line(
                "The counters omit private cache services. Their comparisons exclude CPU, memory and disk traffic."
            )
        line()
        for group in ORDER:
            subset = [r for r in rows if r["step"]["group"] == group]
            if not subset:
                continue
            line(f"## {group}\n")
            line(
                "| Host | Project | Comparison | Baseline | Status | Elapsed | Time result | Time target | Resource targets | Reproduce |"
            )
            line("|---|---|---|---|---|---|---|---|---|---|")
            for row in sorted(subset, key=loss, reverse=True):
                s = row["step"]
                values = delta(row, "wall_ns") if row["status"] in VALID else "—"
                line(
                    f"| {row['host']} | {row['project']} | {s['comparison']} | {NAMES[row['baseline']]} | {row['status']} | {values} | "
                    f"{row.get('verdict', '—')} | {row.get('target', '')} | {row.get('limits', '—')} | `{s['reproduce']}` |"
                )
            line()
            samples = [r for r in subset if r["status"] in VALID]
            if not samples:
                continue
            for metric in (*METRICS, "diagnostic_ns"):
                measured = [r for r in samples if metric in metrics(r)]
                if not measured:
                    continue
                line(f"### {metric}\n")
                line(
                    "| Host | Project | Comparison | Baseline | Baseline / Subrosa / change / % | Resource result | Extra seconds | Reproduce |"
                )
                line("|---|---|---|---|---|---|---|---|")
                for r in sorted(
                    measured, key=lambda r: difference(r, metric)[2] or 0, reverse=True
                ):
                    s = r["step"]
                    extra = difference(r, "wall_ns")[2] / 1e9
                    line(
                        f"| {r['host']} | {r['project']} | {s['comparison']} | {NAMES[r['baseline']]} | {delta(r, metric)} | "
                        f"{r['resources'].get(metric, '')} | {extra:+.9f} | `{s['reproduce']}` |"
                    )
                line()
        for label, tool, total in session_times(rows):
            line(
                f"{label} · Seven edits and switches · {NAMES[tool]} / Subrosa · {delta(total, 'wall_ns')}\n"
            )
        line("## Setup outside the timer\n")
        for label, text in setup_costs(rows).items():
            line(f"- {label} · {text}")
    return summary


def delta(row, metric):
    a, b, change, rate = difference(row, metric)
    return " / ".join(
        "—" if n is None else str(n)
        for n in (
            a,
            b,
            None if change is None else f"{change:+}",
            None if rate is None else f"{rate:+.3f}%",
        )
    )


if __name__ == "__main__":
    output = Path(sys.argv[1])
    print(tables(output, collect(output)), output / "report.html")
