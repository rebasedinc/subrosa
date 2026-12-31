"""Compare `sr fmt` with `cargo fmt`: the texts that they write, the code that they lose or leave alone, and what a run needs.

Each tool formats its own copy of a project, as a user does. A formatter removes blank rows at the end of a file, so each file gets some
before a run. They show which files the tool formatted. rustfmt reads each option, and `sr` runs as with stable Rust. So an option that `sr`
ignores there shows in its text. `faults` names what stops a release.
"""
import importlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
from collections import Counter, defaultdict
from concurrent.futures import ProcessPoolExecutor
from contextlib import suppress
from datetime import datetime, timezone
from difflib import SequenceMatcher
from functools import cache, reduce
from itertools import cycle
from pathlib import Path
from statistics import median

from benchmark import require, save
from benchmark_checks import ROOT
from project_worker import ENV, SR, XTASK, execute, source
from results import joined

native = importlib.import_module("benchmark-host")

TOOLS = {"sr": ["env", "RUSTUP_TOOLCHAIN=stable", str(SR), "fmt"], "cargo": ["cargo", "fmt", "--all"]}
GROUPS = ("changes", "fails", "loses", "leavesAlone", "changesAgain")
# Why a tool gives a file no format, by the text of its error. It refuses each other file.
REASONS = {"couldn't find file": "missing", "failed to resolve mod": "missing", " exceeded ": "endless", "no error": "silent", "": "refused"}
# The repositories that also show what a run needs, and the edition of their code.
EDITIONS = {"tokio": "2021", "uv": "2024", "zed": "2024"}
# The options of rustfmt that select a report or a check, and the edition, which Cargo gives. They change no text.
REPORTS = {"color", "edition", "emit_mode", "error_on_line_overflow", "error_on_unformatted", "make_backup", "print_misformatted_file_names",
           "required_version", "show_parse_errors", "unstable_features"}
BLANK = b"\n\n\n"
TOKEN = re.compile(rb'''(?P<note>//[^\n]*|/\*(?s:/\*.*?\*/|.)*?\*/)'''
                   rb'''|(?P<text>\b[bc]?r(?P<raw>\#*)"(?s:.*?)"(?P=raw)|\b[bc]?"(?s:\\.|[^"\\])*"|"(?s:\\.|[^"\\])*")'''
                   rb'''|(?P<word>b?'(?:\\[^\n]{1,10}?|[^\\'\n])'|(?:r\#)?\w+)|\s+|.''')


def private():
    """Take the store and the admission service of this run. Each process of the pool reads this module again."""
    ENV.update(SUBROSA_STORE=f"{os.environ['WORK']}/store", SUBROSA_ADMISSION=f"{os.environ['WORK']}/a")


def package(tree, edition="2024"):
    """An empty package for texts of our own."""
    (tree / "src").mkdir(parents=True)
    (tree / "Cargo.toml").write_text(f'[package]\nname = "a"\nversion = "0.1.0"\nedition = "{edition}"\n')


def formatted(tool, tree, texts, alone=(), seconds=120):
    """Run a tool on these texts. Give the text of each file that it formatted, and what it prints. rustfmt writes LF into a file with CRLF, and
    `sr fmt` keeps CRLF, so the line ends do not count."""
    for path, text in texts.items():
        (tree / path).write_bytes(text + BLANK)
    try:
        _, _, log = execute([*alone, *TOOLS[tool]], tree, seconds, with_status=True)
    except OSError as error:
        # The tool never ends, or it crashes.
        return {}, f"error: {error}"
    after = {path: (tree / path).read_bytes().replace(b"\r\n", b"\n") for path in texts}
    return {path: text for path, text in after.items() if not text.endswith(BLANK)}, log.replace(f"{tree}/", "")


def words(text):
    """Each word with its row. A string or a character is one word. Both tools merge `#[derive]`, write `extern "C"` and shorten `use x as x`."""
    row = 0
    for token in TOKEN.finditer(re.sub(rb'\b(extern)\s+"C"|\b(\w+)\s+as\s+\2\b', rb"\1\2", text)):
        if token["note"]:
            yield from ((row + part, (word, "note")) for part, line in enumerate(token[0].split(b"\n")) for word in re.findall(rb"\w+", line))
        elif token.lastgroup and token[0] != b"derive":
            # The spaces after a backslash at the end of a row are no part of a string.
            yield row, re.sub(rb"\\\n\s*", b"", token[0]) if token["text"] and token["raw"] is None else token[0]
        row += token[0].count(b"\n")


def lost(text, mine):
    """The published row with the most words that a formatter lost, and the row of its text with the most new ones. None if the words are equal."""
    old, new = list(words(text)), list(words(mine))
    before, after = (Counter(word for _, word in side) for side in (old, new))

    def richest(side, found, wanted):
        rows = defaultdict(Counter)
        for row, word in found:
            rows[row][word] += 1
        row = max(rows, key=lambda row: (rows[row] & wanted).total())
        return row + 1, side.split(b"\n")[row].decode(errors="replace")[:120]

    if before != after:
        line, row = richest(text, old, before - after) if before - after else (None, "")
        return line, row, richest(mine, new, after - before)[1] if after - before else None


def spread(text, steps=(3, 4, 5)):
    """The text with more spaces in each gap between two words. A tool that lays out code removes them, and one that copies code keeps them. The
    number changes from gap to gap, so code that moves as one block shows too. The rows of a comment move with its start. The spaces in a string
    are data."""
    steps, more = cycle(steps), 0

    def wider(token):
        nonlocal more
        if token[0].isspace():
            more = next(steps)
            return token[0] + b" " * more
        return token[0] if token["text"] else re.sub(rb"\n(?![\r\n])", b"\n" + b" " * more, token[0])

    return TOKEN.sub(wider, text)


def layout(text):
    """The text without the spaces before the rows of a string. rustfmt moves such a row with its macro, but no tool must."""
    return TOKEN.sub(lambda token: re.sub(rb"\n[ \t]+", b"\n", token[0]) if token["text"] else token[0], text)


def edits(old, new):
    """Each place where the rows of two texts differ: its start and its end in the old rows, and in the new ones."""
    return [rows for tag, *rows in SequenceMatcher(None, old, new).get_opcodes() if tag != "equal"]


def difference(text, old, new):
    """The first place that differs in two texts of a formatter: its line in the published text, and its first six rows in each of the two."""
    rows = [side.split(b"\n") for side in (old, new)]
    row = next((row for row, pair in enumerate(zip(*rows)) if pair[0] != pair[1]), min(map(len, rows)))
    (_, end, _, stop), *_ = edits(*(side[row:row + 100] for side in rows))
    # A place without a row in one of the texts shows the next row too.
    more = not end or not stop
    shown = ("\n".join([line.decode(errors="replace")[:120] for line in side[row:row + size + more][:6]] + ["…"] * (size + more > 6))
             for side, size in zip(rows, (end, stop)))
    # The next words of the row show its place. The same words can occur twice, so the place with the same number of words before it counts.
    known, below = [(word[0], word.start()) for word in re.finditer(rb"\w+", text)], b"\n".join(rows[0][row:])
    names, wanted = [name for name, _ in known], re.findall(rb"\w+", below[:4096])[:8]
    before = len(re.findall(rb"\w+", old)) - len(re.findall(rb"\w+", below))
    places = [at for at in range(len(names)) if wanted and names[at:at + len(wanted)] == wanted]
    place = min(places, key=lambda at: abs(at - before), default=None)
    return None if place is None else text.count(b"\n", 0, known[place][1]) + 1, *shown


def switch(first, crossed, widened):
    """What the first run of `sr fmt` changes in the texts of `cargo fmt`: the rows, and the files in which `cargo fmt` left such a row alone."""
    lines, differs = {"all": 0, "changed": 0}, {"read": 0, "leftAlone": 0}

    def rows(places):
        """The old rows of these places. A place without one is between two rows."""
        return {row for start, end, *_ in places for row in (range(start, end) or (start - 1, start))}

    for path, text in first["cargo"].items():
        lines["all"] += text.count(b"\n")
        mine, moved = crossed["sr"].get(path, text), widened["cargo"].get(path)
        if mine != text:
            changed = edits(text.split(b"\n"), mine.split(b"\n"))
            lines["changed"] += sum(max(end - row, stop - start) for row, end, start, stop in changed)
            if moved:
                alone = edits(layout(text).split(b"\n"), layout(moved).split(b"\n"))
                differs["read"] += 1
                differs["leftAlone"] += not rows(changed).isdisjoint(rows(alone))
    return {"lines": lines, "differs": differs}


@cache
def known():
    """Each option of rustfmt with its default value, and true if stable Rust ignores it."""
    text = execute(["rustfmt", "--unstable-features", "--help=config"])
    return {name: (default.lower(), bool(nightly)) for name, default, nightly in
            re.findall(r"^ *(\w+) .* Default: (.*?)( \(unstable\))?$", text, re.M) if name not in REPORTS}


def configurations(tree, log):
    """For each published configuration that changes a text, the options that a tool does not apply with stable Rust. A default value changes none."""
    for path in (*tree.rglob("rustfmt.toml"), *tree.rglob(".rustfmt.toml")):
        with suppress(ValueError):
            keys = [key for key, value in tomllib.loads(path.read_text()).items() if key in known() and str(value).lower() != known()[key][0]]
            if keys:
                yield {"sr": [key for key in keys if f"`{key}`" in log], "cargo": [key for key in keys if known()[key][1]]}


def reasons(errors):
    """How many files have each reason."""
    found = Counter(next(reason for text, reason in REASONS.items() if text in error) for error in errors)
    return {reason: found[reason] for reason in REASONS.values()}


def differences(name, texts, logs, first, second, crossed, widened):
    """A row for each place where a tool refuses a file, loses a word, changes its own text or that of the other tool, or leaves code alone."""
    for path in sorted(first["sr"].keys() | first["cargo"].keys()):
        text = texts[path].replace(b"\r\n", b"\n")
        for tool, other in (("sr", "cargo"), ("cargo", "sr")):
            groups, mine, theirs = {}, first[tool].get(path), first[other].get(path)
            twice, changed, kept = (run[tool].get(path) for run in (second, crossed, widened))
            # The text of `cargo fmt` gave this one. With wider gaps, it must give the same.
            base = twice if tool == "cargo" else changed
            if mine is None:
                errors = [row for row in logs[tool].splitlines() if row.lower().startswith("error")] or ["no error"]
                groups["fails"] = None, min(errors, key=lambda row: path not in row)[:120], None
            else:
                groups["loses"] = lost(text, mine)
                if twice != mine:
                    groups["changesAgain"] = difference(text, mine, twice or b"")
                if theirs and changed != theirs:
                    groups["changes"] = difference(text, theirs, changed or b"")
                if kept and base and kept != base and (kept := layout(kept)) != (base := layout(base)):
                    groups["leavesAlone"] = difference(text, kept, base)
            yield from ({"project": name, "file": path, "line": found[0], "tool": tool, "group": group, "before": found[1], "after": found[2]}
                        for group, found in groups.items() if found)


def compare(project):
    """The section of one project."""
    with tempfile.TemporaryDirectory(dir=os.environ["WORK"]) as work:
        work, name, revisions = Path(work), project, {}
        if project.startswith("github:"):
            repository, commit, *_ = project.removeprefix("github:").split()
            name = repository.split("/")[1]
            revisions[name] = {"repository": repository, "commit": commit}
        tree, trees = source({}, project, work), {tool: work / tool for tool in TOOLS}
        for copy in trees.values():
            shutil.copytree(tree, copy, symlinks=True, ignore=shutil.ignore_patterns(".git"))
        texts = {path.relative_to(tree).as_posix(): path.read_bytes() for path in tree.rglob("*.rs") if path.is_file() and not path.is_symlink()}
        first, logs = {}, {}
        for tool in TOOLS:
            first[tool], logs[tool] = formatted(tool, trees[tool], texts)

        def again(given):
            """The next run of each tool. A tool that formatted nothing gets none, because it can need the complete time again."""
            return {tool: formatted(tool, trees[tool], texts | given[tool])[0] if first[tool] else {} for tool in TOOLS}

        second, crossed = again(first), again({"sr": first["cargo"], "cargo": first["sr"]})
        # A file that keeps its text cannot show code that a tool leaves alone.
        apart = {path: spread(text) for path, text in first["cargo"].items() if not re.search(rb"rustfmt(::|_)skip", text)}
        widened = {tool: {path: run[path] for path in run.keys() & apart.keys()} for tool, run in again(dict.fromkeys(TOOLS, apart)).items()}
        rows, options = list(differences(name, texts, logs, first, second, crossed, widened)), {}
        settings = list(configurations(tree, logs["sr"]))
        for tool, key in ((tool, key) for fails in settings for tool in TOOLS for key in fails[tool]):
            options.setdefault(key, dict.fromkeys(TOOLS, 0))[tool] += 1
        # A broken file that no tool can format does not count.
        files = first["sr"].keys() | first["cargo"].keys()
        return {
            "revisions": revisions, "files": len(files), "same": sum(first["sr"].get(path) == first["cargo"].get(path) for path in files),
            "configurations": len(settings), "options": options, **switch(first, crossed, widened),
            "tools": {tool: {"groups": {group: sum((row["tool"], row["group"]) == (tool, group) for row in rows) for group in GROUPS},
                             "reasons": reasons(row["before"] for row in rows if (row["tool"], row["group"]) == (tool, "fails")),
                             "configurations": sum(not fails[tool] for fails in settings)} for tool in TOOLS},
            "differences": rows, "rows": costs(name, trees, first) if revisions else []}


def cost(command, tree, store, given=os.devnull):
    """The elapsed time, the CPU time and the peak memory of a command, in a control group of its own. The kernel needs up to 10 ms to move a
    process there, so the clock starts after the move. A resident size also counts the pages of a library that the kernel maps at once: one
    `rustfmt` with one file had 34, 53 and 94 MiB, by the state of the page cache."""
    group, log = Path(tempfile.mkdtemp(dir=os.environ["SUBROSA_BENCH_CGROUP"])), store.parent / "log"
    enter = ["timeout", "300", "bash", "-c", 'echo $$ >"$0/cgroup.procs" && echo $EPOCHREALTIME >&2 && exec "$@"', group]
    with open(given, "rb") as text, open(log, "wb") as output:
        status = subprocess.call([*enter, *command], cwd=tree, env=ENV | {"SUBROSA_STORE": str(store)}, stdin=text, stdout=output,
                                 stderr=subprocess.STDOUT)
        ended = time.time()
    started, _, said = log.read_text(errors="replace").partition("\n")
    require(status == 0, f"{command} exits {status}. {said[-3000:]}")
    cpu = dict(map(str.split, (group / "cpu.stat").read_text().splitlines()))["usage_usec"]
    return {"time": round(1e9 * (ended - float(started))), "cpu": int(cpu) * 1000, "memory": int((group / "memory.peak").read_text())}


def costs(project, trees, texts):
    """What a run needs. Each tool has a project in its own layout, so a check passes. `cargo fmt` keeps nothing for a repeat."""
    samples = defaultdict(lambda: {tool: [] for tool in TOOLS})
    paths = sorted(texts["sr"].keys() & texts["cargo"].keys(), key=lambda path: len(texts["sr"][path]))
    require(paths, f"No file of {project} has a text of both tools")
    middle = paths[len(paths) // 2]
    for tool, tree in trees.items():
        for path, text in texts[tool].items():
            (tree / path).write_bytes(text)
    commands = {"sr": ([str(SR), "fmt"], [str(SR), "fmt", "--stdin", middle]), "cargo": (TOOLS["cargo"], ["rustfmt", "--edition", EDITIONS[project]])}
    for turn in range(3):
        for tool, (command, editor) in commands.items():
            tree, text, store = trees[tool], texts[tool][middle], trees[tool].parent / f"store-{turn}"
            used = {"clean check": cost([*command, "--check"], tree, store)}
            used["repeated check"] = cost([*command, "--check"], tree, store) if tool == "sr" else used["clean check"]
            (tree / middle).write_bytes(text + b"\nfn  edited(){}\n")
            used["format after one edit"] = cost(command, tree, store)
            require((tree / middle).read_bytes() == text + b"\nfn edited() {}\n", f"{tool} does not format {middle} of {project}")
            (tree / middle).write_bytes(text)
            used["one file from an editor"] = cost(editor, tree, store, tree / middle)
            for workflow, needs in used.items():
                for metric, value in needs.items():
                    samples[workflow, metric][tool].append(value)
    return [{"project": project, "workflow": workflow, "metric": metric} | row for (workflow, metric), row in samples.items()]


def capabilities(work):
    """What each tool does with a file that has an error, and on a machine without a network and a Rust toolchain."""
    tree, home, rows = work / "tree", work / "home", []
    package(tree)
    home.mkdir()
    alone = ["sudo", "-n", "unshare", "-n", "setpriv", f"--reuid={os.getuid()}", f"--regid={os.getgid()}", "--clear-groups", "env", "-i",
             "PATH=/usr/bin:/bin", f"HOME={home}", *(f"{name}={ENV[name]}" for name in ("SUBROSA_STORE", "SUBROSA_ADMISSION"))]
    for name, text, before in (("A file with a syntax error stops only itself", b"fn (", []),
                               ("Works without a network and without a Rust toolchain", b"fn a() {}\n", alone)):
        texts = {"src/lib.rs": b"mod a;\nmod b;\n", "src/a.rs": text, "src/b.rs": b"fn  b(){}\n"}
        rows.append({"name": name, "command": "sr fmt", "results": {
            tool: "yes" if "src/b.rs" in formatted(tool, tree, texts, before)[0] else "no" for tool in TOOLS}})
    return rows


def examples():
    """The examples for each open issue of rustfmt in our list. The tests of rsc-fmt hold them. An issue can have one for each style."""
    packages = json.loads(execute(["cargo", "metadata", "--format-version=1", "--locked"]))["packages"]
    file, = (Path(package["manifest_path"]).with_name("tests") / "fixtures/issues.toml" for package in packages if package["name"] == "rsc-fmt")
    rows, issues = tomllib.loads(file.read_text())["issue"] if file.exists() else [], {}
    for row in rows:
        issues.setdefault(row["number"], []).append(row)
    return issues.values()


def issue(rows):
    """The tools that have the defect of an open issue of rustfmt in one of our examples. They give no text, lose a word, change their own text,
    or give another one for wider gaps."""
    results = dict.fromkeys(TOOLS, "correct")
    for row in rows:
        with tempfile.TemporaryDirectory(dir=os.environ["WORK"]) as work:
            tree, text = Path(work) / "tree", row["source"].encode()
            package(tree, row.get("edition", "2024"))
            (tree / "rustfmt.toml").write_text(row.get("options", ""))
            for tool in TOOLS:
                def run(given, tool=tool, tree=tree):
                    return formatted(tool, tree, {"src/lib.rs": given}, seconds=10)[0].get("src/lib.rs")

                mine = run(text)
                # An attribute can keep the layout of its rows, so they move together.
                if mine is None or lost(text, mine) or run(mine) != mine or layout(run(spread(text, (3,))) or b"") != layout(mine):
                    results[tool] = "defect"
    return {"number": rows[0]["number"], "defect": rows[0]["defect"], "results": results}


def faults(section):
    """What stops a release. Print what a run needs."""
    found = [f"{row['group']}: {row['project']} {row['file']}:{row['line']}: {row['before']}" for row in section["differences"]
             if row["tool"] == "sr" and row["group"] in ("loses", "changesAgain")]
    found += [f"no: {row['name']}" for row in section["capabilities"] if row["results"]["sr"] == "no"]
    found += [f"issue {row['number']} came back: {row['defect']}" for row in section["issues"] if row["results"]["sr"] == "defect"]
    for row in section["rows"]:
        ours, theirs = (median(row[tool]) for tool in TOOLS)
        name, scale = f"{row['project']}, {row['workflow']}, {row['metric']}", 2**20 if row["metric"] == "memory" else 1e6
        print(f"{name}: sr {ours / scale:,.1f}, cargo {theirs / scale:,.1f}")
        # rustfmt alone formats the file of an editor.
        if row["metric"] == "cpu" and row["workflow"] != "one file from an editor" and ours > theirs / 2:
            found.append(f"{name}: more than half of cargo fmt")
    return found


def main(selection="", *repositories):
    if not selection or set(repositories) - EDITIONS.keys() or "SR" not in os.environ:
        sys.exit(f"Select crates, such as list:1/2, top:100 or syn. Add {', '.join(EDITIONS)}, and give the candidate with --sr PATH")
    require(not repositories or "SUBROSA_BENCH_CGROUP" in os.environ, "The costs need a control group. Start .github/run-with-memory --benchmark")
    out, date = ROOT / "benchmark_results/format", datetime.now(timezone.utc).isoformat(timespec="seconds")
    # The list names repositories too, for the builds.
    _, *crates = (project for project in execute([XTASK, "compat", "select", selection]).splitlines() if not project.startswith("github:"))
    require(crates, f"{selection} selects no crate of crates.io")
    pinned = [project for project in execute([XTASK, "compat", "select", "pinned"]).splitlines() if project.split()[0].split("/")[-1] in repositories]
    out.mkdir(parents=True)
    with native.exclusive(), tempfile.TemporaryDirectory(prefix="sr-", dir="/var/tmp", ignore_cleanup_errors=True) as work:
        # The tools print the real path.
        os.environ["WORK"] = os.path.realpath(work)
        private()
        # A repository has the machine alone, because it also shows what a run needs.
        measured = [compare(project) for project in pinned]
        with ProcessPoolExecutor(os.cpu_count(), initializer=private) as pool:
            sections, issues = list(pool.map(compare, crates)), list(pool.map(issue, examples()))
        # A page shows the first differences, so the crates with the most downloads come first.
        section = reduce(joined, sections + measured)
        versions = {"sr": execute([SR, "--version"]).split()[1], "cargo": execute(["rustfmt", "--version"])}
        section |= {
            "revision": execute(["git", "rev-parse", "HEAD"]), "date": date, "machine": "format",
            "list": crates,
            "host": json.loads(execute([XTASK, "lab", "machine"])), "capabilities": capabilities(Path(os.environ["WORK"])), "issues": issues,
            "tools": {tool: {"version": versions[tool]} | section["tools"][tool] for tool in TOOLS}}
    save(out / "format.json", section)
    print(f"{section['files']:,} files, {section['same']:,} with equal text, {section['configurations']} configurations, {len(issues)} issues")
    for tool, counts in section["tools"].items():
        print(f"{tool}: {counts['configurations']} configurations,", ", ".join(f"{group} {count:,}" for group, count in counts["groups"].items()))
    found = faults(section)
    require(not found, "\n".join(found))


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
