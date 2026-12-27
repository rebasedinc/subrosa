"""Compare `sr lsp` with rust-analyzer and Rust Glancer: their answers, the time and memory that they need, and their answers after random edits.

Each server gets its own copy of a pinned project. Its first session fills the caches. The second one counts, as on the next morning of a
developer. A crash of `sr lsp`, or an answer that a fresh `sr lsp` does not give, is an error. Another server that does not work has no result.
"""
import importlib
import json
import os
import queue
import random
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import suppress
from datetime import datetime, timezone
from pathlib import Path
from statistics import quantiles

import programs
from benchmark import discard, require, save
from benchmark_checks import ROOT
from project_worker import CHANNEL, ENV, XTASK, execute, source

native = importlib.import_module("benchmark-host")

PROJECTS = ("ripgrep", "tokio", "uv")
SERVERS = ("sr", "rustAnalyzer", "rustGlancer")
ROWS = {"first answer after a start": "time", "save to diagnostics": "time", "at rest": "memory", "at its peak": "memory", "after the edits": "memory"}
# The files that a person has open, the names of each kind and the renames in a project, and the random edits with their batches.
FILES, NAMES, RENAMES, EDITS, BATCHES = 24, 100, 30, 500, 10
# A statement at the start of a function, and the code of rustc for its error.
ERRORS = {"E0308": 'let _: u8 = "text";', "E0425": "planted();", "E0599": '"".planted();', "E0382": "let a = String::new(); drop(a); drop(a);",
          "E0004": "match 1u8 { 0 => {} }"}
BODY = re.compile(r"^( *)(?:pub(?:\([a-z: ]+\))? )?(?:const )?(?:async )?(?:unsafe )?fn \w+[^\n]*\{\n(.*?)^\1\}$", re.M | re.S)
TOKEN = re.compile(r"""//[^\n]*|/\*.*?\*/|b?r(#*)".*?"\1|b?"(?:\\.|[^"\\])*"|b?'(?:\\[^']+|[^'\\])'|'\w+|#\[[^\n]*|\d\w*|(?P<name>[A-Za-z_]\w*)""", re.S)
KEYWORDS = set("as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return "
               "self Self static struct super trait true type unsafe use where while _".split())
# What comes before a name that the line defines.
NEW = re.compile(r"\b(let|mut|fn|for|struct|enum|mod|trait|type|const|static|ref|as)\s*$|\blet\b[^=]*$|\bfor\b((?!\bin\b)[^=])*$|\|[^|]*$")
DEFINED = re.compile(r"^ *(?:pub(?:\([a-z: ]+\))? )?(?:const |async |unsafe )*(?:fn|struct|enum|let|let mut) (\w{4,})\b", re.M)
# The start of a file up to a place inside a trait or an `impl` of one. A new name there needs a change of the trait.
TRAIT = re.compile(r"^(?:unsafe )?(?:impl\b[^\n]* for |(?:pub(?:\([a-z: ]+\))? )?trait )[^\n]*\n(?:(?!^\}).*\n)*\Z", re.M)
CAPABILITIES = {
    "window": {"workDoneProgress": True}, "workspace": {"configuration": True, "workspaceEdit": {"documentChanges": True}},
    "textDocument": {"synchronization": {"didSave": True}, "hover": {"contentFormat": ["markdown"]}, "publishDiagnostics": {},
                     "completion": {"contextSupport": True, "completionItem": {"snippetSupport": True, "labelDetailsSupport": True, "insertReplaceSupport": True}}},
    "experimental": {"serverStatusNotification": True}}


def resident(pid):
    """The bytes that a process and each process below it hold. A page of several processes counts one time."""
    total = 0
    with suppress(OSError, TypeError):
        total = int(re.search(r"^Pss:\s+(\d+)", Path(f"/proc/{pid}/smaps_rollup").read_text(), re.M)[1]) * 1024
        for children in Path(f"/proc/{pid}/task").glob("*/children"):
            total += sum(map(resident, children.read_text().split()))
    return total


class Server:
    """An editor with some open files, and its language server."""

    def __init__(self, tool, command, root, texts, log):
        self.tool, self.command, self.root, self.texts, self.log, self.crashes, self.number, self.peak = tool, command, root, dict(texts), log, 0, 0, 0
        self.start()

    def start(self):
        self.began, self.inbox, self.answers, self.shown, self.work = time.monotonic(), queue.Queue(), {}, {}, set()
        # Only rust-analyzer tells when a start has no more work.
        self.quiet = self.tool != "rustAnalyzer"
        with self.log.open("ab") as log:
            self.process = subprocess.Popen(self.command, cwd=self.root, env=ENV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log)
        threading.Thread(target=self.read, args=(self.process.stdout, self.inbox), daemon=True).start()
        threading.Thread(target=self.watch, args=(self.process,), daemon=True).start()
        # Rust Glancer shows the errors of `cargo check` only with this setting.
        settings = {"diagnostics": {"onSave": True}} if self.tool == "rustGlancer" else None
        self.call("initialize", {
            "processId": os.getpid(), "rootUri": self.root.as_uri(), "capabilities": CAPABILITIES, "initializationOptions": settings,
            "workspaceFolders": [{"uri": self.root.as_uri(), "name": self.root.name}]}, 120)
        self.tell("initialized", {})
        for file, text in self.texts.items():
            self.tell("textDocument/didOpen", {"textDocument": {"uri": self.uri(file), "languageId": "rust", "version": 0, "text": text}})

    def watch(self, process):
        while process.poll() is None:
            self.peak = max(self.peak, resident(process.pid))
            time.sleep(0.5)

    @staticmethod
    def read(stream, inbox):
        with suppress(OSError, ValueError, TypeError):
            while head := stream.readline():
                while (line := stream.readline()) != b"\r\n":
                    head += line
                inbox.put((time.monotonic(), json.loads(stream.read(int(re.search(rb"(?i)content-length: *(\d+)", head)[1])))))
        inbox.put((time.monotonic(), None))

    def uri(self, file):
        return (self.root / file).as_uri()

    def write(self, message):
        body = json.dumps({"jsonrpc": "2.0"} | message).encode()
        with suppress(OSError):
            self.process.stdin.write(b"Content-Length: %d\r\n\r\n%b" % (len(body), body))
            self.process.stdin.flush()

    def tell(self, method, params):
        self.write({"method": method, "params": params})

    def take(self, at, message):
        method, params = message.get("method"), message.get("params") or {}
        if method and "id" in message:
            self.write({"id": message["id"], "result": [None] * len(params["items"]) if method == "workspace/configuration" else None})
        elif method == "$/progress" and params["value"]["kind"] != "report":
            (self.work.add if params["value"]["kind"] == "begin" else self.work.discard)(params["token"])
        elif method == "experimental/serverStatus":
            self.quiet = params["quiescent"]
        elif method == "textDocument/publishDiagnostics":
            self.shown[params["uri"]] = params["diagnostics"]
        elif "id" in message:
            self.answers[message["id"]] = at, message

    def wait(self, done, seconds):
        """Read messages until `done` gives a value. A server that ends by itself starts again."""
        end = time.monotonic() + seconds
        while not (value := done()) and (left := end - time.monotonic()) > 0:
            try:
                at, message = self.inbox.get(timeout=left)
            except queue.Empty:
                break
            if message is None:
                self.crashes += 1
                require(self.crashes < 5, f"{self.tool} ended five times: {self.log.read_text(errors='replace')[-2000:]}")
                self.start()
                break
            self.take(at, message)
        return value

    def call(self, method, params, seconds=60):
        """The answer of one request, and its time in nanoseconds."""
        self.number += 1
        number, start = self.number, time.monotonic()
        self.write({"id": number, "method": method, "params": params})
        at, message = self.wait(lambda: self.answers.pop(number, None), seconds) or (time.monotonic(), {"error": {"message": "no answer"}})
        return message.get("result", message.get("error")), int((at - start) * 1e9)

    def ask(self, method, file, offset, **more):
        text = self.texts[file]
        place = {"line": text.count("\n", 0, offset), "character": offset - text.rfind("\n", 0, offset) - 1}
        return self.call(f"textDocument/{method}", {"textDocument": {"uri": self.uri(file)}, "position": place} | more)

    def change(self, file, text):
        self.number += 1
        self.texts[file] = text
        self.tell("textDocument/didChange", {"textDocument": {"uri": self.uri(file), "version": self.number}, "contentChanges": [{"text": text}]})

    def store(self, file, text):
        self.change(file, text)
        (self.root / file).write_text(text)
        self.tell("textDocument/didSave", {"textDocument": {"uri": self.uri(file)}})

    def settle(self):
        """Wait until the server reports no work for one second."""
        while self.wait(lambda: self.work or not self.quiet, 1):
            require(self.wait(lambda: not self.work and self.quiet, 900), f"{self.tool} is still busy after 15 minutes")

    def complete(self, file, offset, word):
        """Remove a name but for its first letter, and ask for it. The list has the order of an editor: an equal name, the names that start
        with the letter, then the others."""
        text, typed = self.texts[file], word[0].lower()
        self.change(file, text[:offset + 1] + text[offset + len(word):])
        answer, cost = self.ask("completion", file, offset + 1, context={"triggerKind": 1})
        self.change(file, text)
        shown = [name for *_, name in sorted((name.lower() != typed, not name.lower().startswith(typed), sort, name)
                                             for name, sort in items(answer) if typed in name.lower())]
        return shown.index(word) if word in shown else None, cost

    def stop(self):
        self.call("shutdown", None, 20)
        self.tell("exit", None)
        with suppress(subprocess.TimeoutExpired):
            self.process.wait(10)
        self.process.kill()


def items(answer):
    """The name that each item of a completion inserts, and its place in the order of the server."""
    rows = answer if type(answer) is list else (answer or {}).get("items", [])
    return [(re.sub(r"\W.*", "", row.get("filterText") or row["label"], flags=re.S), row.get("sortText") or row["label"]) for row in rows]


def plain(answer):
    """An answer without what can differ between two equal ones: the order of a list, and the private data of the server."""
    if type(answer) is dict and "items" in answer or type(answer) is list and answer and "label" in answer[0]:
        return sorted(name for name, _ in items(answer))
    return sorted(json.dumps(row, sort_keys=True) for row in answer) if type(answer) is list else answer


def given(answer):
    """Whether a server gave something. An error has a message."""
    return bool(answer) and not (type(answer) is dict and "message" in answer)


def names(text):
    """Each name in the function bodies of a file that its line uses and does not define: its place, its text and its kind."""
    for body in BODY.finditer(text):
        for token in TOKEN.finditer(text, body.start(2), body.end(2)):
            word, at = token["name"], token.start()
            before, after = text[text.rfind("\n", 0, at) + 1:at], text[token.end():token.end() + 2]
            if word and len(word) > 1 and word not in KEYWORDS and not (after[:1] == ":" and after != "::"):
                if before.endswith("::"):
                    yield at, word, "path"
                elif before.rstrip().endswith(".") and not before.rstrip().endswith(".."):
                    yield at, word, "member"
                elif not NEW.search(before):
                    yield at, word, "plain"


def spread(rows, count):
    """Some rows at equal distances."""
    return rows[::max(1, len(rows) // count)][:count]


def mutate(chance, text):
    """An edit of a person who writes: a line goes, comes from another place, or is not complete."""
    if not (bodies := list(BODY.finditer(text))):
        return text
    body = chance.choice(bodies)
    lines = body[2].splitlines(keepends=True) or ["\n"]
    at, line = chance.randrange(len(lines)), chance.choice(lines)
    lines[at:at + 1] = chance.choice([[], [lines[at], line], [f"{lines[at][:chance.randrange(len(lines[at]))]}\n"]])
    return text[:body.start(2)] + "".join(lines) + text[body.end(2):]


class Project:
    """One project: its questions, the errors of `cargo check`, and the sessions of each server."""

    def __init__(self, name, work, commands):
        self.name, self.work, self.commands = name, work, commands
        plan, = json.loads(execute([XTASK, "lab", "run", name, "build", native.machine(), "--plan"]))["hosts"]
        project, = plan["projects"]
        self.repository, self.commit = project["url"].removeprefix("https://github.com/").removesuffix(".git"), project["revision"]
        work.mkdir()
        self.tree = source({}, f"github:{self.repository} {self.commit}", work)
        (self.tree / "rust-toolchain.toml").write_text(f'[toolchain]\nchannel = "{CHANNEL}"\n')
        require(not self.errors(self.tree), f"{name} does not compile")
        # rustc names each file that it compiled.
        found = {Path(path) for file in (self.tree / "target/debug").rglob("*.d") for path in re.findall(r"^(\S+\.rs):$", file.read_text(), re.M)}
        texts = {path.as_posix(): (self.tree / path).read_text() for path in sorted(found) if "src" in path.parts and not path.is_absolute()}
        rows = {path: list(names(text)) for path, text in texts.items() if text.isascii()}
        self.texts = {path: texts[path] for path in spread([path for path, row in rows.items() if len({kind for *_, kind in row}) == 3], FILES)}
        self.names = [row for wanted in ("plain", "path", "member")
                      for row in spread([(path, at, word) for path in self.texts for at, word, kind in rows[path] if kind == wanted], NAMES)]
        # A server that works lists an item of the file itself.
        self.easy = next((path, at, word) for path in self.texts for at, word, kind in rows[path]
                         if kind == "plain" and re.search(rf"^(?:pub )?(?:fn|struct|enum) {word}\b", texts[path], re.M))
        # The new name must be clear without a server: the project defines the old one at one place, and no trait has it.
        defined = Counter(word for text in texts.values() for word in DEFINED.findall(text))
        self.renames = spread([(path, match.start(1), match[1]) for path, text in self.texts.items() for match in DEFINED.finditer(text)
                               if defined[match[1]] == 1 and not TRAIT.search(text[:text.rfind("\n", 0, match.start(1)) + 1])], RENAMES)
        self.planted = [(path, self.plant(self.texts[path], ERRORS[code])) for path, code in zip(spread(list(self.texts), len(ERRORS)), ERRORS)]
        self.trees = {tool: work / tool for tool in commands}
        for tree in self.trees.values():
            shutil.copytree(self.tree, tree, symlinks=True, ignore=shutil.ignore_patterns("target"))
        execute([commands["sr"][0], "import"], self.trees["sr"])

    @staticmethod
    def plant(text, statement):
        body = next(BODY.finditer(text))
        return f"{text[:body.start(2)]}{body[1]}    {statement}\n{text[body.start(2):]}"

    @staticmethod
    def errors(tree):
        """The errors of `cargo check`: the code, the file and the line of each one."""
        _, text, _ = execute(["cargo", "check", "--workspace", "--all-targets", "--message-format=json"], tree, with_status=True)
        messages = [event["message"] for event in map(json.loads, text.splitlines()) if event["reason"] == "compiler-message"]
        return {((message["code"] or {}).get("code"), span["file_name"], span["line_start"] - 1) for message in messages if message["level"] == "error"
                for span in message["spans"] if span["is_primary"]}

    def server(self, tool, texts):
        return Server(tool, self.commands[tool], self.trees[tool], texts, self.work / f"{tool}.log")

    def first(self, tool):
        """The first session of a server: a save, and all the work that follows it."""
        server, (path, text) = self.server(tool, self.texts), next(iter(self.texts.items()))
        server.settle()
        server.store(path, text)
        server.settle()
        server.stop()

    def session(self, tool):
        """The session that counts: what the server answers, and what that costs."""
        server, costs, limit = self.server(tool, self.texts), defaultdict(list), time.monotonic() + 300
        while server.complete(*self.easy)[0] is None:
            require(time.monotonic() < limit, f"{tool} gives no answer after a start")
            time.sleep(0.02)
        costs["first answer after a start"].append(int((time.monotonic() - server.began) * 1e9))
        server.settle()
        costs["at rest"].append(resident(server.process.pid))
        ranks, answered = [], Counter()
        for row in self.names:
            rank, cost = server.complete(*row)
            ranks.append(rank)
            costs["completion"].append(cost)
        for path, at, _ in self.names:
            for request in ("hover", "definition"):
                answer, cost = server.ask(request, path, at)
                costs[request].append(cost)
                answered[request] += given(answer)
        changes, renamed = defaultdict(set), 0
        for number, (path, at, word) in enumerate(self.renames):
            answer, cost = server.ask("rename", path, at, newName=f"{'Renamed' if word[0].isupper() else 'renamed_'}{number}")
            costs["rename"].append(cost)
            edits = [(change["textDocument"]["uri"], change["edits"]) for change in (answer or {}).get("documentChanges", []) if "edits" in change]
            edits += (answer or {}).get("changes", {}).items()
            renamed += bool(edits)
            for uri, rows in edits:
                changes[uri.removeprefix(server.root.as_uri() + "/")] |= {
                    (*(row["range"][end][part] for end in ("start", "end") for part in ("line", "character")), row["newText"]) for row in rows}
        shown = []
        for path, text in self.planted:
            began = time.monotonic()
            server.store(path, text)
            if server.wait(lambda: any(row.get("severity") == 1 for row in server.shown.get(server.uri(path), [])), 120):
                costs["save to diagnostics"].append(int((time.monotonic() - began) * 1e9))
            server.settle()
            shown.append({(row.get("code"), uri.removeprefix(server.root.as_uri() + "/"), row["range"]["start"]["line"])
                          for uri, rows in server.shown.items() for row in rows if row.get("severity") == 1})
            server.store(path, self.texts[path])
            server.settle()
        chance, states = random.Random(self.name), []

        def question():
            asked = [(method, path, at) for path, text in server.texts.items() for at, *_ in names(text) for method in ("completion", "hover", "definition")]
            asked = chance.sample(asked, EDITS // BATCHES)
            states.append((dict(server.texts), asked, [plain(server.ask(*row)[0]) for row in asked]))

        for _ in range(BATCHES):
            for _ in range(EDITS // BATCHES):
                path = chance.choice(list(self.texts))
                server.change(path, mutate(chance, server.texts[path]))
            question()
        # `sr lsp` declines a hover and a definition that an unsaved edit can change. So the last questions follow an undo of all edits.
        for path, text in self.texts.items():
            server.change(path, text)
        question()
        costs["after the edits"].append(resident(server.process.pid))
        server.stop()
        costs["at its peak"].append(server.peak)
        return {"ranks": ranks, "answered": answered, "changes": changes, "renamed": renamed, "shown": shown, "states": states, "crashes": server.crashes, "costs": costs}

    def fresh(self, tool, state):
        """What a new server answers on the texts of a state."""
        texts, asked, _ = state
        server = self.server(tool, texts)
        server.settle()
        answers = [plain(server.ask(*question)[0]) for question in asked]
        server.stop()
        return answers

    def rename(self, changes):
        """The errors of `cargo check` after all renames of a server together."""
        with tempfile.TemporaryDirectory(dir=self.work) as temp:
            tree = Path(temp) / "tree"
            shutil.copytree(self.tree, tree, symlinks=True, ignore=shutil.ignore_patterns("target"))
            for path, rows in changes.items():
                lines = (tree / path).read_text().splitlines(keepends=True)
                for line, start, last, stop, new in sorted(rows, reverse=True):
                    lines[line:last + 1] = [lines[line][:start] + new + lines[last][stop:]]
                (tree / path).write_text("".join(lines))
            return len(self.errors(tree))

    def answers(self, tool, session, checked, fresh):
        """What a server got right. The first number of each pair is the same for each server."""
        found = [(wanted & shown, shown - wanted) for wanted, shown in zip(checked, session["shown"])]
        pairs = [pair for (*_, old), new in zip(session["states"], fresh) for pair in zip(old, new)]
        save(self.work.parent / f"{self.name}-{tool}.json", {
            "names": self.names, "ranks": session["ranks"], "renames": self.renames, "changes": {path: sorted(rows) for path, rows in session["changes"].items()},
            "checked": [sorted(map(str, rows)) for rows in checked], "shown": [sorted(map(str, rows)) for rows in session["shown"]],
            "different": [pair for pair in pairs if pair[0] != pair[1]], "costs": session["costs"]})
        return {"names": len(self.names), "listed": sum(rank is not None for rank in session["ranks"]),
                "firstFive": sum(rank is not None and rank < 5 for rank in session["ranks"]), **session["answered"],
                "renames": len(self.renames), "renamed": session["renamed"], "renameErrors": self.rename(session["changes"]),
                "errors": sum(map(len, checked)), "found": sum(len(both) for both, _ in found), "extra": sum(len(extra) for _, extra in found),
                "edits": EDITS, "asked": len(pairs), "answered": sum(given(old) for old, _ in pairs), "same": sum(old == new for old, new in pairs),
                "crashes": session["crashes"]}


def attempt(work, tool):
    """What a server gives, or None if it does not work. `sr lsp` must work."""
    try:
        return work(tool)
    except (OSError, RuntimeError, ValueError) as error:
        if tool == "sr":
            raise
        print(f"{tool} has no result. {error}", file=sys.stderr)


def compare(name, work, commands):
    """The section of one project. The first sessions run at the same time, and so do the fresh servers. The sessions that count run alone."""
    project = Project(name, work, commands)
    with ThreadPoolExecutor(len(commands)) as pool:
        list(pool.map(lambda tool: attempt(project.first, tool), commands))
    sessions = {tool: session for tool in commands if (session := attempt(project.session, tool))}
    checked = []
    for path, text in project.planted:
        (project.tree / path).write_text(text)
        checked.append(project.errors(project.tree))
        (project.tree / path).write_text(project.texts[path])
    with ThreadPoolExecutor(4) as pool:
        fresh = {tool: pool.map(lambda state, tool=tool: project.fresh(tool, state), session["states"]) for tool, session in sessions.items()}
        answers = {tool: attempt(lambda tool: project.answers(tool, sessions[tool], checked, fresh[tool]), tool) for tool in sessions}
    listed = {tool: [rank is not None for rank in session["ranks"]] for tool, session in sessions.items()}
    against, differences = dict.fromkeys(SERVERS[1:]), []
    for other in list(sessions)[1:]:
        pairs = list(zip(listed["sr"], listed[other], project.names))
        groups = {"same": (True, True), "onlySr": (True, False), "onlyOther": (False, True), "neither": (False, False)}
        against[other] = {"groups": {group: sum((ours, theirs) == wanted for ours, theirs, _ in pairs) for group, wanted in groups.items()}}
        for wanted in ("onlySr", "onlyOther"):
            differences += [row for ours, theirs, row in pairs if (ours, theirs) == groups[wanted]][:25]
    costs = {tool: session["costs"] for tool, session in sessions.items()}

    def latency(tool, request):
        if tool in costs:
            points = quantiles(costs[tool][request], n=20)
            return {"p50": points[9], "p95": points[18], "count": len(costs[tool][request])}

    return {
        "revisions": {name: {"repository": project.repository, "commit": project.commit}},
        "projects": {name: {tool: answers.get(tool) for tool in SERVERS}}, "against": {name: against},
        "requests": [{"project": name, "request": request} | {tool: latency(tool, request) for tool in SERVERS}
                     for request in ("completion", "hover", "definition", "rename")],
        "differences": [{"project": name, "file": path, "line": project.texts[path].count("\n", 0, at) + 1, "name": word,
                         "listed": {tool: listed[tool][project.names.index((path, at, word))] if tool in listed else None for tool in SERVERS}}
                        for path, at, word in dict.fromkeys(differences)],
        "rows": [{"project": name, "workflow": workflow, "metric": metric} | {tool: tool in costs and costs[tool][workflow] or None for tool in SERVERS}
                 for workflow, metric in ROWS.items()]}


def main(*selected):
    if not selected or set(selected) - set(PROJECTS) or "SR" not in os.environ:
        sys.exit(f"Select {' or '.join(PROJECTS)}, and give the candidate with --sr PATH")
    out, date, faults = ROOT / "benchmark_results/editor", datetime.now(timezone.utc).isoformat(timespec="seconds"), []
    out.mkdir(parents=True)
    with native.exclusive(), tempfile.TemporaryDirectory(prefix="sr-", dir="/var/tmp", ignore_cleanup_errors=True) as temp:
        temp = Path(temp)
        ENV.update(SUBROSA_STORE=str(temp / "store"), SUBROSA_ADMISSION=str(temp / "a"))
        glancer = programs.install("rust-glancer", temp)
        commands = {"sr": [os.environ["SR"], "lsp"], "rustAnalyzer": ["rust-analyzer"], "rustGlancer": [str(temp / "rust-glancer"), "lsp"]}
        versions = {tool: execute([commands[tool][0], "--version"]) for tool in SERVERS[:2]} | {"rustGlancer": glancer}
        for name in selected:
            section = compare(name, temp / name, commands)
            for path in temp.glob("*.json"):
                path.rename(out / path.name)
            save(out / name / "editor.json", {
                "revision": execute(["git", "rev-parse", "HEAD"]), "date": date, "machine": "editor",
                "host": json.loads(execute([XTASK, "lab", "machine"])), "versions": versions} | section)
            ours = section["projects"][name]["sr"]
            print(name, json.dumps(section["projects"][name], indent=1), flush=True)
            if ours["crashes"] or ours["same"] < ours["asked"]:
                faults.append(f"{name}: {ours['crashes']} crashes, and {ours['asked'] - ours['same']} of {ours['asked']} answers differ from a new server")
    require(not faults, f"sr lsp is not stable. {'; '.join(faults)}")


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
