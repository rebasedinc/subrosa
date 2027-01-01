"""Exercise the batches and the report of a comparison."""
import gzip
import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
import zipfile
from contextlib import nullcontext, redirect_stdout
from datetime import date, timedelta
from itertools import repeat
from pathlib import Path
from unittest.mock import patch

import buck2
import first_test
from format import difference, layout, lost, reasons, spread, switch
from migration import changed_files, policy_changes, same_errors
from project_report import EXCEPTIONS, assigned, collect, judged, label, losses, report, verdict
from project_worker import CHANNEL, cargo_tests, channels, compare_tests, execute, sr_tests
from projects import batches
from results import exceptions, main as publish
from speed import repeated
from supply_chain import audit, cargo_audit, cargo_deny

LOCK = "sha256:" + "a" * 64


def selection(operation):
    return {"projects": ["a 1.0.0", "b 2.0.0"], "selection": "top:2", "revision": "1234567" + "0" * 33,
                "toolchain": "stable", "jobs": batches(operation, "linux-x64", 2)}


class Projects(unittest.TestCase):
    def test_batch_coverage(self):
        """Each check must read the exact selection once, including the last short batch."""
        projects = [f"package{i} 1.0.0" for i in range(10001)]
        jobs = batches("all", "linux-x64", len(projects)) + batches("supply-chain", "linux-x64", len(projects))
        for operation, batch in (("build", 1000), ("migration", 250), ("supply-chain", 250)):
            parts = [assigned({"projects": projects}, job) for job in jobs if job["operation"] == operation]
            self.assertEqual([len(p) for p in parts], [batch] * (10000 // batch) + [1])
            self.assertEqual([p for part in parts for p in part], projects)
        self.assertEqual(len([job for job in jobs if job["operation"] == "resolution"]), 1)

    def test_advisory_identity(self):
        """A process exit alone cannot show a lost advisory or a changed severity."""
        package = {"name": "time", "version": "0.1.45"}
        entry = {"package": package, "advisory": {"id": "RUSTSEC-2020-0071"}}
        stock = {"database": {"advisory-count": 1}, "vulnerabilities": {"count": 1, "list": [entry]}, "warnings": {}}
        expected = [("time", "0.1.45", "RUSTSEC-2020-0071", "error")]
        self.assertEqual(cargo_audit((1, json.dumps(stock), "")), {"exit": 1, "findings": expected})
        report = {"type": "supply-chain", "snapshot": "b" * 64, "packages": 1}
        diagnostic = {"type": "diagnostic", "severity": "error", "code": "SR6020",
                      "message": "package `time 0.1.45` violates `RUSTSEC-2020-0071`"}
        stream = "\n".join(map(json.dumps, [report, diagnostic]))
        self.assertEqual(audit((1, stream, ""), "b" * 64, "file", []),
                         {"exit": 1, "findings": expected, "packages": 1})
        with self.assertRaisesRegex(ValueError, "snapshot"):
            audit((1, stream, ""), "c" * 64, "file", [])
        with self.assertRaisesRegex(ValueError, "exit status"):
            audit((0, stream, ""), "b" * 64, "file", [])

    def test_deny_status(self):
        """A ban and a license refusal set independent exit bits even when both concern one package. A warning that depends on
        the order of the threads of cargo-deny is no finding, because two runs of one project then differ."""
        fields = {"severity": "error", "graphs": [{"Krate": {"name": "demo", "version": "1.0.0"}}], "message": "policy"}
        events = [{"type": "diagnostic", "fields": {**fields, "code": code}} for code in ("banned", "rejected")]
        events.append({"type": "diagnostic", "fields": {**fields, "severity": "warning", "graphs": [],
                                                       "code": "allowed-crate-without-build-script"}})
        events.append({"type": "summary", "fields": {"advisories": {"errors": 0}, "bans": {"errors": 1},
                                                    "licenses": {"errors": 1}, "sources": {"errors": 0}}})
        stderr = "\n".join(map(json.dumps, events))
        self.assertEqual(cargo_deny((6, "", stderr)), {"exit": 6, "findings": [
            ("demo", "1.0.0", "denied-package", "error"), ("demo", "1.0.0", "license", "error")]})
        with self.assertRaisesRegex(ValueError, "expected 6"):
            cargo_deny((4, "", stderr))

    def test_repeat_changes(self):
        """Root equality cannot hide a missing member manifest or a changed independent lock."""
        with tempfile.TemporaryDirectory() as temp:
            first, other = (Path(temp) / name for name in ("first", "other"))
            for tree in (first, other):
                (tree / "member").mkdir(parents=True)
                (tree / "subrosa.toml").write_text("[package]")
            (first / "member/subrosa.toml").write_text("[package]")
            (first / "subrosa.fuzz.lock").write_bytes(b"1")
            (other / "subrosa.fuzz.lock").write_bytes(b"2")
            self.assertEqual(changed_files(first, other), ["member/subrosa.toml", "subrosa.fuzz.lock"])

    def test_policy_escalation(self):
        """An output preference must not silently authorize a required full-lock check."""
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / ".cargo").mkdir()
            text = "[output]\nquiet = true\n"
            (root / ".cargo/audit.toml").write_text(text, newline="\n")
            (root / "subrosa.toml").write_text(
                '[policy]\nrequired = ["supply-chain"]\n[policy.supply-chain]\nscope = "full-lock"\n'
                'cargo-policy = { ".cargo/audit.toml" = "[output]\\nquiet = true\\n" }\n')
            issues = []
            policy_changes(root, {".cargo/audit.toml": text.encode()}, issues, "import")
            self.assertEqual(issues, [{"stage": "import", "error": "Import requires a supply-chain check",
                                       "scope": "full-lock"}])

    def test_incomplete_audit(self):
        """A matching refusal is evidence. A missing exported audit cannot count as a match."""
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            plan = selection("supply-chain")
            plan["rustsec"] = "d" * 40
            part = root / "part-supply-chain-linux-x64-0"
            part.mkdir()
            clean = {"exit": 0, "findings": []}
            refusal = {"exit": 4, "findings": [["demo", "1.0.0", "license", "error"]], "packages": 1}
            checks = {"lock": LOCK, "registry": clean, "file": {**clean, "packages": 0},
                      "cargo": refusal, "native": refusal, "exported": refusal, "exported-registry": clean}
            rows = [{"project": p, "workspaces": ["."], "audits": {".": checks.copy()},
                     "consistent": True, "snapshot": "a" * 64, "tools": ["audit", "deny"], "issues": []} for p in plan["projects"]]
            rows[1] |= {"consistent": False, "failed": ["."]}
            rows[1]["issues"] = [{"workspace": ".", "issues": [{"stage": "import", "error": "New requirement"}]}]
            path = part / "rows.jsonl"
            path.write_text("\n".join(map(json.dumps, rows)))
            with redirect_stdout(None), self.assertRaisesRegex(ValueError, r"b 2\.0\.0 \. · import · New requirement"):
                report(plan, root, root / "out")
            summary = json.loads((root / "out/summary.json").read_text())
            self.assertEqual((summary["complete"], summary["supply_chain_differences"]), (True, 1))
            rows[0]["audits"]["."]["native"] = {**clean, "packages": 1}
            path.write_text("\n".join(map(json.dumps, rows)))
            with self.assertRaisesRegex(ValueError, "Unreported audit difference"):
                collect(plan, plan["jobs"], root, root / "out")
            del rows[0]["audits"]["."]["exported"]
            path.write_text("\n".join(map(json.dumps, rows)))
            with self.assertRaisesRegex(ValueError, "Missing audit"):
                collect(plan, plan["jobs"], root, root / "out")

    def test_exceptions(self):
        """An exception excuses one workspace until its last day. It hides no other failure, and no failure after that day. A pass
        that needed it ends with it, so a release then stops."""
        day = date(2027, 1, 31)
        entries = [{"project": "a/b", "workspace": "fuzz", "cause": "SR1003.", "until": day}]
        items = [{"workspace": ".", "built": True}, {"workspace": "fuzz", "unavailable": True},
                 {"workspace": "tools", "built": False}]
        row = {"project": "github:a/b 0123456 plan"}
        for today, failed, unavailable in ((day, ["tools"], False), (day + timedelta(1), ["fuzz", "tools"], True)):
            verdict(row, items, ("built",), entries, today)
            self.assertEqual((row["failed"], row["unavailable"]), (failed, unavailable))
        for days, end in ((-1, self.assertRaisesRegex(SystemExit, "^These exceptions ended: a/b on ")), (0, nullcontext())):
            with patch.dict(EXCEPTIONS, {"migration": [{"project": "a/b", "until": date.today() + timedelta(days)}]}, clear=True), end:
                exceptions()

    def test_losses(self):
        """A release stops for a build or a passed test that only Cargo has. A test that `sr` leaves out in silence is such a loss.
        A test that fails under Cargo too is none, and a killed tool gives no verdict. An exception excuses only what it names."""
        both = {"cargo": "works", "sr": "works"}
        only = {"stage": "tests", "error": "", "cargo": ["io::left_out passed", "red passed", "old failed"], "sr": ["red failed", "old passed"]}
        unstable = {"stage": "flaky tests", "error": "", "cargo": [], "sr": ["net failed"]}
        for row, lost in (({"cargo": "works", "sr": "fails"}, ["the build"]), ({"cargo": "works", "sr": "timeout"}, ["the build"]),
                          ({"cargo": "works", "sr": "unavailable"}, []), ({"cargo": "fails", "sr": "fails"}, []), ({}, []),
                          (both | {"tests": {"cargo": {}}}, ["each test"]), (both | {"tests": both, "issues": [unstable]}, []),
                          (both | {"tests": both, "issues": [only]}, ["io::left_out", "red"])):
            self.assertEqual(losses({"issues": []} | row), lost, row)
        day = date(2027, 1, 31)
        entries = [{"project": "o/r", "loses": [loss], "cause": f"{loss}:", "until": day} for loss in ("io::*", "red")]
        entries += [entries[0] | {"project": "o/other", "loses": ["*"]}]
        failed = {"failed": {"github:o/r 0a": "why"}, "known": {}}
        known = {"failed": {}, "known": {"github:o/r 0a": "io::*: Ends 2027-01-31. red: Ends 2027-01-31."}}
        for lost, today, result in ((["io::left_out", "red"], day, known), (["red", "new"], day, failed), (["red"], day + timedelta(1), failed)):
            self.assertEqual(judged([("github:o/r 0a", lost, "why")], entries, today), result)

    def test_build_judge(self):
        """Cargo excuses a failed build of `sr` only with the same errors. A full disk stopped Cargo too, which hid `SR5009`."""
        def error(stage, message, code=""):
            return {"stage": stage, "diagnostic": {"severity": "error", "code": code, "message": message}}

        count = error("build", "build failed · 1 crate had errors (example-diesel-postgres)", "SR5003")
        link = error("build", "linking with `sr.exe` failed: exit code: 1")
        script = error("build", "the build script of `proc-macro-test` failed: exit code: 101", "SR5009")
        same = error("cargo", "linking with `link.exe` failed: exit code: 1181")
        full = error("cargo", "failed to write `full.rmeta`: Disk quota exceeded (os error 122)")
        for issues, excused in (([count, link, same, full], True), ([count, link, full], False), ([script, link, same], False),
                                ([count, full], False), ([count, link], False)):
            self.assertEqual(same_errors(issues), excused, issues)

    def test_independent_results(self):
        """A Cargo failure must preserve a Subrosa success. A duplicate cannot hide a missing project."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plan = {"projects": ["a 1.0.0", "b 2.0.0"]}
            jobs = batches("build", "linux-x64", 2)
            part = root / "part-build-linux-x64-0"
            part.mkdir()
            problem = {"stage": "cargo", "diagnostic": {"severity": "error", "message": "unused dependency"}}
            first = json.dumps({"project": "a 1.0.0", "cargo": "fails", "sr": "works", "lock": LOCK, "issues": [problem]}) + "\n"
            path = part / "rows.jsonl"
            path.write_text(first)
            result = collect(plan, jobs, root, root / "out")
            self.assertFalse(result["complete"])
            self.assertEqual(result["missing"], ["b 2.0.0"])
            row = {"project": "a 1.0.0", "platform": "linux-x64", "tests": None, "lock": LOCK}
            self.assertEqual([json.loads(line) for line in (root / "out/builds.jsonl").read_text().splitlines()], [
                {**row, "tool": "cargo", "result": "fails", "reason": "cargo · unused dependency"},
                {**row, "tool": "sr", "result": "works", "reason": None}])
            path.write_text(first + first)
            with self.assertRaisesRegex(ValueError, "Duplicate"):
                collect(plan, jobs, root, root / "out")
            # The comparison of the graphs chooses the crates of a `graphs` job, so the selection does not name them.
            path.write_text(first)
            part.rename(root / "part-graphs-linux-x64-0")
            job = {"id": "graphs-linux-x64-0", "operation": "graphs", "platform": "linux-x64", "projects": plan["projects"]}
            self.assertEqual(collect({"projects": []}, [job], root, root / "out")["missing"], ["b 2.0.0"])

    def test_build_signal(self):
        """The summary must separate a Subrosa failure from an unavailable baseline. Each one alone stops a release."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plan = selection("build")
            part = root / "part-build-linux-x64-0"
            part.mkdir()
            problem = {"stage": "sr", "diagnostic": {"severity": "error", "message": "compiler error"}}
            first = {"project": "a 1.0.0", "cargo": "works", "sr": "fails", "lock": LOCK, "issues": [problem]}
            second = {"project": "b 2.0.0", "cargo": "timeout", "sr": "works", "unavailable": True,
                      "issues": [{"stage": "cargo", "error": "deadline"}]}
            (part / "rows.jsonl").write_text(json.dumps(first) + "\n" + json.dumps(second))
            with redirect_stdout(None), self.assertRaisesRegex(ValueError, r"exceptions\.toml:\na 1\.0\.0 · sr · compiler error$"):
                report(plan, root, root / "out")
            summary = json.loads((root / "out/summary.json").read_text())
            self.assertEqual((summary["complete"], summary["findings"], summary["cargo_only"]), (False, 2, 1))
            self.assertEqual(summary["results"]["build-linux-x64"]["unavailable"], ["b 2.0.0"])
            (part / "rows.jsonl").write_text(json.dumps(second))
            with redirect_stdout(None), self.assertRaisesRegex(ValueError, "Incomplete comparison"):
                report(plan, root, root / "out")

    def test_channels(self):
        """Each toolchain file counts. A CI action can have the same name, and its directory is no toolchain file (iri-string 0.7.16)."""
        with tempfile.TemporaryDirectory() as temp:
            (Path(temp) / ".github/actions/rust-toolchain").mkdir(parents=True)
            (Path(temp) / "rust-toolchain").write_text("1.80.0\n")
            self.assertEqual(channels(Path(temp)), sorted(["1.80.0", CHANNEL, "stable"]))

    def test_server_left_behind(self):
        """The end of `cargo test` ends the wait. A test of rustls leaves a server that holds the output open."""
        server = "import time; time.sleep(60)"
        command = f"import subprocess, sys; subprocess.Popen([sys.executable, '-c', {server!r}], stdout=sys.stdout); print('done')"
        self.assertEqual(execute([sys.executable, "-c", command], seconds=20, merged=True), "done")

    @staticmethod
    def cargo_stream(targets, output):
        artifacts = [{"reason": "compiler-artifact", "package_id": f"path+file:///workspace/{package}#0.1.0",
                      "target": {"kind": [kind], "name": name}, "profile": {"test": True},
                      "executable": f"/workspace/target/debug/deps/{binary}"} for package, kind, name, binary in targets]
        return "\n".join([*map(json.dumps, artifacts), '{"reason":"build-finished","success":true}', output])

    def test_test_identity_and_completion(self):
        """Two packages can run the same target and test. Swapping failures loses a pass. A late error voids the run."""
        packages = ["left", "right"]
        targets = [(name, "test", "shared", f"shared-{i}") for i, name in enumerate(packages)]

        def cargo(outcomes):
            log = "    Finished test\n"
            for i, outcome in enumerate(outcomes):
                passed = outcome == "passed"
                log += (f"     Running tests/shared.rs (target/debug/deps/shared-{i})\n"
                        f"test same ... {'ok' if passed else 'FAILED'}\n"
                        f"test result: {'ok' if passed else 'FAILED'}. {int(passed)} passed; {int(not passed)} failed; 0 ignored;\n")
            return (101 if "failed" in outcomes else 0), self.cargo_stream(targets, log), ""

        def sr(outcomes):
            events = [{"type": "build", "failed": []}]
            events.extend({"type": "case", "package": package, "kind": "test", "crate": "shared", "name": "same", "outcome": end}
                          for package, end in zip(packages, outcomes))
            events.extend({"type": "test", "status": "exit 0" if end == "passed" else "exit 101"} for end in outcomes)
            events.append({"type": "tests", "selected": 2, "unstarted": 0, "runs": 2, "filtered": 0, "passed": outcomes.count("passed"),
                           "failed": outcomes.count("failed"), "ignored": 0})
            return "\n".join(map(json.dumps, events))

        green, red = ["passed", "passed"], ["passed", "failed"]
        with tempfile.TemporaryDirectory() as tree:
            tools = ("cargo", Path(tree)), ("sr", Path(tree))
            for theirs, ours, lost in [(green, green, []), (red, red, []), (green, red, ["right/test:shared same"]),
                                       (red, red[::-1], ["left/test:shared same"]), (red, green, [])]:
                row = {"cargo": "works", "sr": "works", "issues": []}
                compare_tests(row, *tools, lambda *_, merged=False, **kw:
                              cargo(theirs) if merged else (int("failed" in ours), sr(ours), ""))
                self.assertEqual(losses(row), lost)
                self.assertEqual(bool(row["issues"]), theirs != ours)
            late = json.dumps({"type": "diagnostic", "severity": "error", "code": "SR5009", "message": "late error"})
            complete = sr(green)
            for code, text in [(1, complete), (0, complete + "\n" + late), (1, complete + "\n" + late),
                               (0, complete.rsplit("\n", 1)[0]), (0, complete.replace('"unstarted": 0', '"unstarted": 1')),
                               (0, complete.replace('"passed": 2', '"passed": 3')),
                               (0, complete.replace('"runs": 2', '"runs": 1')), (0, complete.replace('"runs": 2', '"runs": 2, "omitted": 1'))]:
                row = {"cargo": "works", "sr": "works", "issues": []}
                with self.assertRaises(RuntimeError):
                    compare_tests(row, *tools, lambda *_, merged=False, **kw: cargo(green) if merged else (code, text, ""))
                self.assertEqual(losses(row), ["each test"])
            log = cargo(green)[1]
            for code, text in [(101, log), (0, log.rsplit("test result:", 1)[0]), (0, log.replace("shared-1)", "missing)"))]:
                with self.assertRaises(RuntimeError):
                    cargo_tests(text, set(), code)

    def test_outcomes(self):
        """Each test counts by its name, also in a program without libtest, after a print of a child, for a file of trybuild on
        Windows, and for the example of a generated file with another line. A target with its own harness is one test, also when
        it prints as libtest does. A lost test and another outcome are differences. A test that fails one time is not."""
        log = """Finished `test` profile [unoptimized + debuginfo] target(s) in 1.00s
     Running unittests src/lib.rs (target/debug/deps/demo-0123456789abcdef)

running 3 tests
test tests::add ... ok
printed by a childtest tests::panics - should panic ... ok
test tests::slow ... ignored, needs a network

test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running tests/plain.rs (target/debug/deps/no_libtest-0123456789abcdef)
no harness
     Running tests/demo.rs (target/debug/deps/demo-fedcba9876543210)
test line 1 ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out

     Running tests/ui.rs (target/debug/deps/ui-0123456789abcdef)

running 1 test
test \x1b[0m\x1b[1mtests\\ui\\one.rs\x1b[0m [should fail to compile] ... \x1b[0m\x1b[1m\x1b[31mmismatch\x1b[0m
test ui ... FAILED

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: test failed, to rerun pass `--test ui`
   Doc-tests demo

running 1 test
test /work/target/debug/build/demo/9ff0ed5995df4b83/out/lib.rs - (line 1) ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s

error: 1 target failed:
    `--test ui`
"""
        artifacts = [("lib", "demo", "demo-0123456789abcdef"), ("test", "no-libtest", "no_libtest-0123456789abcdef"),
                     ("test", "demo", "demo-fedcba9876543210"), ("test", "ui", "ui-0123456789abcdef")]
        log = self.cargo_stream([("demo", *target) for target in artifacts], log)
        cases = [("tests::add", "passed"), ("tests::panics", "passed"), ("tests::slow", "ignored"), ("no_libtest", "passed"),
                 ("demo", "passed"), ("tests/ui/one.rs", "failed"), ("OUT_DIR/lib.rs -", "passed")]

        def stream(cases):
            # `sr` runs a trybuild test that it does not replace as Cargo does. Its files are then no tests.
            replaced = {"type": "diagnostic", "code": "SR1018" if ("ui", "failed") in cases else "SR3004", "severity": "warning",
                        "message": "tests/ui.rs: the trybuild test `ui` is not imported as written"}
            failure = {"type": "diagnostic", "code": "SR5077", "severity": "error", "message": "a text with \u2028"}
            filtered = {"type": "case", "package": "demo", "kind": "test", "crate": "ui", "name": "ui", "outcome": "filtered"}
            events = [replaced, {"type": "build", "failed": []}, failure, filtered]
            names = {"no_libtest": "no-libtest", "OUT_DIR/lib.rs -": "sr-generated/60ae/build/demo-87f7/out/lib.rs - (line 7)"}
            for name, end in cases:
                kind, target = ("lib", "demo") if name.startswith(("tests::", "OUT_DIR")) else ("test", names.get(name, name))
                if name.endswith(".rs"):
                    kind, target = "ui", "ui-ui"
                events.append({"type": "case", "package": "demo", "kind": kind, "crate": target,
                               "name": names.get(name, name), "outcome": end})
            outcomes = [end for _, end in cases]
            events.extend({"type": "test", "status": "exit 101" if end == "failed" else "exit 0"} for end in outcomes)
            events.append({"type": "tests", "selected": len(cases), "unstarted": 0, "runs": len(cases), "filtered": 1,
                           **{key: outcomes.count(key) for key in ("passed", "failed", "ignored")}})
            return "\n".join(json.dumps(event, ensure_ascii=False) for event in events)

        red = [("tests::add", "failed"), *cases[1:]]
        flaky = {"stage": "flaky tests", "error": "Only sr: tests::add failed (1)", "cargo": [], "sr": ["tests::add failed"]}
        lost = {"stage": "tests", "error": "Only cargo: tests::add passed (1)", "cargo": ["tests::add passed"], "sr": []}
        whole = [("ui", "failed") if name.endswith("one.rs") else (name, end) for name, end in cases]
        def run(*_, merged=False, **__):
            return (101, next(logs), "") if merged else (1, stream(next(answers)), "")

        with tempfile.TemporaryDirectory() as tree:
            (Path(tree) / "fixture").mkdir()
            (Path(tree) / "fixture/Cargo.toml").write_text("test = [")
            (Path(tree) / "Cargo.toml").write_text('[package]\nname = "demo"\n[[test]]\nname = "no-libtest"\nharness = false\n[[test]]\nname = "ui"\n[[test]]\nname = "demo"\nharness = false\n')
            tools = ["cargo", Path(tree)], ["sr", tree]
            for runs, issues in (([whole], []), ([cases], []), ([red, cases], [flaky]), ([red, cases[1:], red], [lost, flaky])):
                logs, answers, row = repeat(log), iter(runs), {"issues": []}
                compare_tests(row, *tools, run)
                self.assertEqual(row["issues"], issues)
            theirs = {"passed": 5, "failed": 1, "ignored": 1}
            both = {"cargo": theirs, "sr": {"passed": 4, "failed": 2, "ignored": 1}}
            self.assertEqual(row["tests"], both)
            # A tool gives no result, as after its time limit: `sr`, or Cargo in a repeat, which takes nothing from `sr`.
            for logs, runs, tests in ((repeat(log), [], {"cargo": theirs}), (iter([log]), [red], both)):
                answers = iter(runs)
                with self.assertRaises(StopIteration):
                    compare_tests(row, *tools, run)
                self.assertEqual(row["tests"], tests)
        with self.assertRaisesRegex(RuntimeError, r"cargo does not compile the tests\. error: no `x`$"):
            cargo_tests("error: no `x`\n", set())
        # An error of the compiler has another form than one of `sr`. A failed build script is no failed crate.
        failure = [{"type": "diagnostic", "reason": "compiler-message", "message": {"level": "error"}},
                   {"type": "diagnostic", "code": "SR5009", "severity": "error", "message": "exit 1"}]
        for build in ([], [{"type": "build", "failed": []}]):
            with self.assertRaisesRegex(RuntimeError, r"sr does not build the tests\. SR5009 exit 1$"):
                sr_tests("\n".join(map(json.dumps, build + failure)))

    def test_buck2(self):
        """The website says how many crates Buck2 builds, how many wait for a rule of a person, and how many do not compile. Buck2 also
        ends with 0 when it builds nothing, and it takes a wrong checksum for an error of the user. Such an end is no result of the crate.
        Another graph than that of Cargo is none too. A build script that a rule starts can need the rule of another package."""
        locked = '[[package]]\nname = "a"\nversion = "1.0.0"\n'

        def reindeer(*groups, lock=locked, error=""):
            def answer(rules):
                """Name the first packages without the rule that runs a script as Cargo does. No rule helps the package `refused`."""
                ruled = {file.parent.name for file in rules.glob("*/fixups.toml") if tomllib.loads(file.read_text()) == {
                    "buildscript": {"run": {"env": {"DEBUG": "true", "NUM_JOBS": "1", "PROFILE": "debug", "RUSTDOC": "rustdoc"}}}}} - {"refused"}
                asked = next((group - ruled for group in groups if group - ruled), ())
                return int(bool(asked or error)), lock, error + "".join(
                    f"[ERROR reindeer::fixups] {name} v1.0.7 has a build script, but fixups/{name}/fixups.toml does not say what to do with it. "
                    "Add `buildscript.run = false` or `buildscript.run = true`\n" for name in asked)
            return answer

        def errors(category, text=None):
            action = {"key": {"owner": "root//third-party:bincode-3 (prelude//platforms:default#9cddb5969014779c)"}, "stderr_content": "1"}
            error = {"error_category": category, "action_error": action if text else None}
            return {"success": "FAIL", "configured": {"prelude//platforms:default#9cddb5969014779c": {"errors": [error]}}, "text": text}
        done, clean = {"success": "SUCCESS", "configured": {}}, reindeer()
        works, fails = ["works", None], ["fails", "bincode-3 · error: https://xkcd.com/2347/"]
        compiler = "warning: old\nerror: https://xkcd.com/2347/\n"
        script = "\nthread 'main' (7) panicked at third-party/a.crate/build.rs:111:5:\nmissing DEP_AWS_LC_ include\nstack backtrace:\n   0: main\n"
        cases = [(clean, 0, done, works, works), (clean, 3, errors("USER", compiler), fails, fails),
                 (clean, 0, None, "unavailable", "unavailable"), (clean, 3, errors("USER"), "unavailable", "unavailable"),
                 (clean, 2, errors("ENVIRONMENT"), "unavailable", "unavailable"),
                 (clean, 12, errors("INFRA", compiler), "unavailable", "unavailable"),
                 (clean, TimeoutError("buck2 exceeded 900 seconds"), None, "unavailable", "unavailable"),
                 (reindeer(error="error: failed to download"), 0, done, "unavailable", "unavailable"),
                 (reindeer(lock=locked.replace("1.0.0", "1.0.1")), 0, done, "unavailable", "unavailable"),
                 (reindeer({"quote", "ring"}, {"libc"}), 0, done, ["needsRule", "quote, ring"], works),
                 (reindeer({"ring"}), 3, errors("USER", script), ["needsRule", "ring"],
                  ["fails", "bincode-3 · panicked at third-party/a.crate/build.rs:111:5: missing DEP_AWS_LC_ include"]),
                 (reindeer({"libc"}), 3, errors("USER"), ["needsRule", "libc"], "unavailable"),
                 (reindeer({"refused"}), 0, done, ["needsRule", "refused"], "unavailable")]
        with tempfile.TemporaryDirectory() as temp:
            temp, commands = Path(temp), []
            (temp / "Cargo.lock").write_text(locked)

            def run(command, directory, seconds=0):
                commands.append(command[1])
                if command[1] == "init":
                    (command[2] / "toolchains").mkdir(parents=True)
                elif command[1] == "build":
                    if isinstance(status, TimeoutError):
                        raise status
                    program = {} if target is None else {"root//project:test": target}
                    command[4].write_text(json.dumps({"results": program, "strings": {"1": (target or {}).get("text")}}))
                    return status, "", "the end"
                elif command[1] == "--third-party-dir":
                    code, lock, text = answer(directory / "third-party/fixups")
                    (directory / "third-party/Cargo.lock").write_text(lock)
                    return code, "", text
                return 0, "", ""
            for number, (answer, status, target, *expected) in enumerate(cases):
                found = buck2.compare(run, "a 1.0.0", temp / "Cargo.lock", temp / str(number), temp, 1)
                self.assertEqual(list(found), ["buck2", "buck2WithBuildScripts"])
                self.assertEqual([one if type(other) is list else one[0] for one, other in zip(found.values(), expected)], expected, number)
            self.assertEqual(commands.count("build"), commands.count("kill"))

    def test_resolution(self):
        """Each crate counts one time for each tool and group, and a lost, repeated or stopped crate is no result."""
        def tool(**fields):
            return {"packages": 2, "copies": 0, "unused": 0, "us": 5} | fields

        def failed(error, **fields):
            return {"error": error, "us": 5} | fields
        extra = {"group": "fewerCopies", "older": 1, "copies": 1, "packages": 3}
        rows = [
            {"root": "syn 3.0.0", "native": "graphs", "sr": tool(), "cargo": tool(unused=4, only={"sr": [], "cargo": ["dep 2.0.0"]}, **extra),
             "buck2": failed("no `=0.0.0-needs-a-rule`", group="onlySr")},
            {"root": "a 1.0.0", "native": "graphs", "sr": tool(packages=0), "cargo": tool(packages=0, group="same"), "buck2": tool(packages=0, group="same")},
            {"root": "b 2.0.0", "native": "conflicts", "sr": failed("conflict"), "cargo": tool(group="onlyOther"), "buck2": tool(group="onlyOther")},
            {"root": "c 1.0.0", "native": "graphs", "sr": failed("Cargo refuses the graph"), "cargo": failed("no c", group="neither"), "buck2": failed("no c", group="neither")},
        ]
        plan = {"projects": [], "index": "1" * 40, "jobs": batches("resolution", "linux-x64", 0)}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            part = root / "part-resolution-linux-x64-0"
            part.mkdir()
            (part / "summary.json").write_text(json.dumps({"selected": 4, "index": [], "date": "2026-12-25", "versions": {}}))

            def result(rows):
                (part / "roots.jsonl").write_text("".join(json.dumps(row) + "\n" for row in rows))
                return collect(plan, plan["jobs"], root, root / "out")
            summary = result(rows)
            self.assertTrue(summary["complete"])
            self.assertEqual(summary["native"], {"graphs": 3, "conflicts": 1, "unsupported": 0, "timeouts": 0, "errors": 0})
            self.assertEqual(summary["tools"], {
                "sr": {"works": 2, "needsRule": 0, "fails": 2, "unusedInLock": 0},
                "cargo": {"works": 3, "needsRule": 0, "fails": 1, "unusedInLock": 1},
                "buck2": {"works": 2, "needsRule": 1, "fails": 1, "unusedInLock": 0}})
            self.assertEqual(summary["counts"], {"same": 1, "fewerCopies": 1, "onlyOther": 1, "neither": 1})
            self.assertEqual((summary["noDependencies"], summary["against"]["cargo"]["olderLine"]), (1, 1))
            self.assertEqual(summary["failed"], {"b 2.0.0": "conflict"})
            self.assertEqual({group: count for group, count in summary["popular"]["buck2"].items() if count}, {"onlySr": 1})
            self.assertEqual([(d["crate"], d["against"], d["group"], d["reason"]) for d in summary["differences"]], [
                ("syn", "buck2", "onlySr", "no `=0.0.0-needs-a-rule`"), ("syn", "cargo", "fewerCopies", "Only cargo: dep 2.0.0"),
                ("b", "buck2", "onlyOther", "conflict"), ("b", "cargo", "onlyOther", "conflict")])
            with gzip.open(root / "out/resolution.csv.gz", "rt") as table:
                self.assertEqual(table.read().splitlines()[1], "syn,3.0.0,2,0,,3,1,4,fewerCopies,1,Only cargo: dep 2.0.0,,,,onlySr,,"
                                 "no `=0.0.0-needs-a-rule`")
            self.assertFalse(result(rows[:3])["complete"])
            self.assertFalse(result(rows[:3] + [rows[3] | {"cargo": failed("stopped", group="neither")}])["complete"])
            with self.assertRaisesRegex(ValueError, "unexpected resolution root"):
                result(rows[:3] + rows[:1])

    def test_build_evidence(self):
        """Two successful builds still need a lock digest, and the tests of both tools or the reason that there are none. A crate that
        Buck2 does not build stops no release."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plan = selection("build")
            self.assertEqual(label(plan), "build_top-2_linux-x64_1234567")
            part = root / "part-build-linux-x64-0"
            part.mkdir()
            rows = [{"project": p, "cargo": "works", "sr": "works", "issues": []} for p in plan["projects"]]
            (part / "rows.jsonl").write_text("\n".join(map(json.dumps, rows)))
            with self.assertRaisesRegex(ValueError, "lock digest"):
                collect(plan, plan["jobs"], root, root / "out")
            rows[0]["issues"] = [{"stage": "tests", "error": "cargo exceeded 600 seconds"}]
            (part / "rows.jsonl").write_text("\n".join(json.dumps(r | {"lock": LOCK}) for r in rows))
            with self.assertRaisesRegex(ValueError, "Missing test results for b"):
                collect(plan, plan["jobs"], root, root / "out")
            rows[1]["tests"] = dict.fromkeys(("cargo", "sr"), {"passed": 1, "failed": 0, "ignored": 0})
            rows[1]["buck2"] = {"buck2": ["needsRule", "libc"], "buck2WithBuildScripts": ["fails", "b-2 · error: no `x`"]}
            (part / "rows.jsonl").write_text("\n".join(json.dumps(r | {"lock": LOCK}) for r in rows))
            with redirect_stdout(None):
                report(plan, root, root / "out")
            summary = json.loads((root / "out/summary.json").read_text())
            self.assertNotIn("migration_failures", summary)
            self.assertEqual(summary["results"]["build-linux-x64"]["counts"],
                             {"cargo works, sr works": 2, "tests not compared": 1, "tests equal": 1,
                              "buck2 needsRule": 1, "buck2WithBuildScripts fails": 1})
            row = {"project": "b 2.0.0", "platform": "linux-x64", "tests": None, "lock": LOCK}
            self.assertEqual([json.loads(line) for line in (root / "out/builds.jsonl").read_text().splitlines()][4:], [
                {**row, "tool": "buck2", "result": "needsRule", "reason": "libc"},
                {**row, "tool": "buck2WithBuildScripts", "result": "fails", "reason": "b-2 · error: no `x`"}])

    def test_published_results(self):
        """The website reads each number from this file. A lost part of the builds, a repository that counts as a crate, a hidden
        difference, or a time in another unit makes a number wrong. So does the lost project or count of a second machine, or a
        number for a tool that did not run. The owner must read each slowdown before the publication. A release with the same input
        must not give `cargo fmt` more texts of `sr fmt` to change than the last one. One project with many differences must not hide
        those of the others. Only private evidence identifies the run that measured a section. A rule that Buck2 needs is no
        difference between Cargo and `sr`."""
        def ran(tool, result="works", passed=None, reason=None):
            tests = passed and {"passed": passed, "failed": 0, "ignored": 0}
            return {"tool": tool, "result": result, "tests": tests, "reason": reason}
        parts = {
            "build-linux-x64": [("a 1.0.0", ran("cargo", passed=3), ran("sr", passed=3), ran("buck2", "needsRule", reason="libc"),
                                 ran("buck2WithBuildScripts")),
                                ("github:o/r 0a", ran("cargo", passed=9), ran("sr", passed=9)),
                                ("slow 1.0.0", ran("cargo", reason="tests · too long"), ran("sr", reason="tests · too long"))],
            "build-windows-x64": [("a 1.0.0", ran("cargo", passed=3), ran("sr", "fails", reason="sr SR5009 · a build script failed"))],
        }
        counts = {"works": 5, "needsRule": 0, "fails": 1, "unusedInLock": 2}
        graphs = {"crates": 6, "noDependencies": 1, "native": {"graphs": 5, "conflicts": 1, "unsupported": 0, "timeouts": 0, "errors": 0},
                  "against": {k: {"groups": {"same": 5, "neither": 1, "fewerCopies": 0, "otherVersions": 0,
                                                 "moreCopies": 0, "onlySr": 0, "onlyOther": 0}} for k in ("cargo", "buck2")}, "popular": {}, "differences": [],
                  "tools": {"cargo": counts}, "index": {"commit": "c", "date": "d", "differences": ["x"]}}
        host = {"cargo": "cargo 1.101.0", "model": "c8a.8xlarge", "cpu": "AMD", "cores": "32", "memory": "MemTotal: 64 kB", "kernel": "Linux 7"}
        plan = {"revision": "0b", "date": "2026-12-25", "published": "2026-12-24", "host": host}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tested = {"counts": {"cargo works, sr works": 9, "tests equal": 6, "tests differ": 1, "tests not compared": 2, "cargo works, sr fails": 1}}
            resolved = {"resolution-linux-arm64": graphs | {"versions": {"cargo": "1.101.0"}}, "graphs-linux-arm64": tested}
            for group, items in [(group, {group: {}}) for group in (*parts, "migration-linux-x64")] + [("resolution-linux-arm64", resolved)]:
                folder = root / "results/1" / group / "benchmark_results/projects" / group
                folder.mkdir(parents=True)
                used = {"buck2": "1 with Reindeer 2"} if group == "build-linux-x64" else {}
                (folder / "summary.json").write_text(json.dumps(plan | used | {"results": items}))
                folder = folder / group if len(items) > 1 else folder
                folder.mkdir(exist_ok=True)
                (folder / "resolution.csv.gz").write_text("table")
                (folder / "builds.jsonl").write_text("".join(
                    json.dumps(row | {"project": project, "platform": group.removeprefix("build-")}) + "\n"
                    for project, *rows in parts.get(group, []) for row in rows))
            edit = {"project": "tokio", "workflow": "one edit"}
            speed = {"revision": "0b", "date": "2026-12-25", "platform": "linux-x64", "host": host, "slower": ["tokio, one edit, cpu"],
                     "rows": [edit | {"metric": "cpu", "cargo": [3000000, 1000000, 2500000], "previous": [2000000], "current": [4000000]},
                              edit | {"metric": "work", "previous": [1], "current": [2]}]}
            (root / "results/2/z").mkdir(parents=True)
            (root / "results/2/speed.json").write_text(json.dumps(speed))
            build = {"project": "ripgrep", "workflow": "cold build", "metric": "disk"}
            (root / "results/2/z/speed.json").write_text(json.dumps(speed | {
                "slower": ["ripgrep, cold build, disk"], "rows": [build | {"previous": [1], "current": [2]}]}))
            for project, sccache in (("ripgrep", None), ("tokio", [5000000])):
                (root / "results/2" / project).mkdir()
                (root / "results/2" / project / "pullRequest.json").write_text(json.dumps({
                    "revision": "0b", "date": "2026-12-28", "machine": f"pull-request-{project}", "host": host,
                    "tools": {"sr": {"commands": ["sr ci"]}}, "defects": {project: ["a lint"]},
                    "rows": [{"project": project, "workflow": "no change", "metric": "time", "sr": [1000000], "sccache": sccache}]}))
            (root / "results/2/editor").mkdir()
            answers = {"project": "tokio", "request": "rename", "rustGlancer": None}
            (root / "results/2/editor/editor.json").write_text(json.dumps({
                "revision": "0b", "date": "2026-12-28", "machine": "editor", "host": host, "rows": [],
                "requests": [answers | {"sr": {"p50": 5000000, "p95": 7500000, "count": 30}}]}))
            layout = {}
            for part in (1, 2):
                layout[part] = root / f"results/3/format-{part}/format.json"
                layout[part].parent.mkdir(parents=True)
                layout[part].write_text(json.dumps({"list": [f"crate{part} 1.0.0"],
                    "revision": "0b", "date": "2026-12-28", "machine": "format", "host": host, "revisions": {}, "files": 100 * part, "same": 90,
                    "options": {"ignore": {"sr": 0, "cargo": part}, "hard_tabs": {"sr": 0, "cargo": 4}}, "capabilities": [{"name": "offline"}],
                    "tools": {"sr": {"version": "0.4.0"}, "cargo": {"version": "1.12.0", "groups": {"changes": 30}}}, "rows": [],
                    "differences": [{"project": f"part {part}", "file": f"{number}.rs", "line": 7, "tool": "cargo", "group": "changes",
                                     "before": "a, b", "after": None} for number in range(30)]}))
            (root / "archives").mkdir()
            program = tarfile.TarInfo("subrosa-linux/sr")
            program.size = 2
            with tarfile.open(root / "archives/subrosa-linux.tar.gz", "w") as archive:
                archive.addfile(program, io.BytesIO(b"sr"))
            with zipfile.ZipFile(root / "archives/subrosa-windows.zip", "w") as archive:
                archive.writestr(zipfile.ZipInfo("subrosa-windows/sr.exe"), "sr 2")
            # A pass can predate the release. Only pinned projects count, even if the job ran a second selection.
            job = "migrate linux 2 of 3 0123456789ab"
            (root / "results/passes.txt").write_text(f"1 2026-12-25T12:00:00Z {job}\n2 2026-12-28T00:00:00Z fuzz linux abcdef012345\n")
            migrated = {"selected": 3, "completed": 3, "imported": 3, "deterministic": 3, "exported": 3, "equivalent": 3,
                      "policy_preserved": 3, "built": 2, "migration_failures": 1}
            for selection in ("pinned:2/3", "libffi-sys"):
                folder = root / "results/1" / job / "benchmark_results/projects" / selection.split(":")[0]
                folder.mkdir(parents=True)
                item = migrated | {"slowest": {"project": 10}} if selection.startswith("pinned") else {}
                (folder / "summary.json").write_text(json.dumps(plan | {"selection": selection, "results": {"migration-linux-x64": item}}))
            release = root / "results", root / "archives", root / "out", "0.4.0", "0c", "0.3.0", "0d", "https://runs", "7", "now"
            with self.assertRaisesRegex(ValueError, "another revision"):
                publish(*release)
            release = (*release[:4], "0b", *release[5:])
            with redirect_stdout(io.StringIO()) as printed:
                publish(*release)
            self.assertIn("speed-linux-x64 is slower: tokio, one edit, cpu\nspeed-linux-x64 is slower: ripgrep, cold build, disk\n",
                          printed.getvalue())
            published = json.loads((root / "out/report.json").read_text())
            self.assertEqual(set(published), {"version", "schema", "resolution", "builds", "performance", "editor",
                                              "format", "pullRequest", "machines"})
            self.assertEqual(published["version"], "0.4.0")
            self.assertEqual(published["builds"]["windows-x64"], {"selected": 1, "both": 0, "sr": 0, "cargo": 1, "unavailable": 0})
            self.assertEqual(published["resolution"]["native"], {"graphs": 5, "conflicts": 1, "unsupported": 0, "timeouts": 0, "errors": 0})
            self.assertEqual(published["resolution"]["noDependencies"], 1)
            self.assertEqual(published["machines"][published["editor"]["machine"]], {"cores": 32, "memory": 65536})
            self.assertEqual(published["format"], {"files": 300, "same": 180, "rows": []})
            self.assertNotRegex(json.dumps(published), r'2026-|https://runs|"previous"|revision|commit|0123456789ab|o/r')
            found = json.loads((root / "out/evidence.json").read_text())
            self.assertEqual(found["checks"], [
                {"name": "migrate", "target": "linux", "key": "0123456789ab", "date": "2026-12-25T12:00:00Z",
                 "run": "https://runs/1", "part": "2 of 3", "revision": "0b", "counts": migrated},
                {"name": "fuzz", "target": "linux", "key": "abcdef012345", "date": "2026-12-28T00:00:00Z", "run": "https://runs/2"}])
            self.assertEqual((root / "out/resolution.csv.gz").read_text(), "table")
            with gzip.open(root / "out/builds.jsonl.gz", "rt") as rows:
                self.assertEqual(len(rows.readlines()), 10)
            with gzip.open(root / "out/format.csv.gz", "rt") as rows:
                self.assertEqual(rows.readlines()[::60], ["project,file,line,tool,group,before,after\n", 'part 2,29.rs,7,cargo,changes,"a, b",\n'])
            second = layout[2].read_text()
            layout[2].write_text(second.replace('"0b"', '"foreign"'))
            with self.assertRaisesRegex(ValueError, "another revision"):
                publish(*release)
            self.assertFalse((root / "out/report.json").exists())
            layout[2].write_text(second.replace('"changes": 30', '"changes": 31'))
            for part in layout.values():
                part.write_text(part.read_text().replace('"0.4.0"', '"0.4.1"'))
            (root / "out/previous.json").write_text(json.dumps(found | {"revision": "0d"}))
            release = (*release[:3], "0.4.1", "0b", "0.4.0", *release[6:])
            with redirect_stdout(None), self.assertRaisesRegex(
                    SystemExit, "changes 61 texts of `sr fmt`, and 60 of the last release"):
                publish(*release)
        self.assertEqual((found["revision"], found["previous"]), ("0b", {"version": "0.3.0", "revision": "0d"}))
        self.assertEqual({name: value["run"] for name, value in found.items() if type(value) is dict and "run" in value}, {
            "resolution": "https://runs/1", "builds": "https://runs/1", "performance": "https://runs/2", "pullRequest": "https://runs/2",
            "editor": "https://runs/2", "format": "https://runs/3", "supplyChain": "https://runs/7"})
        self.assertEqual(found["machines"], dict.fromkeys(
            ["build-linux-x64", "build-windows-x64", "resolution-linux-arm64", "speed-linux-x64", "pull-request-ripgrep",
             "pull-request-tokio", "format", "editor"],
            {"name": "c8a.8xlarge", "cpu": "AMD", "cores": 32, "memory": 65536, "os": "Linux 7"}))
        self.assertEqual(found["resolution"]["tools"], {"cargo": {"version": "1.101.0"} | counts})
        self.assertEqual(found["resolution"]["index"], {"commit": "c", "date": "d"})
        self.assertEqual(found["resolution"]["tested"], {"crates": 8, "same": 6})

        def counted(version, tests, **results):
            return {"version": version, "works": 0, "needsRule": 0, "fails": 0, "unavailable": 0, "tests": tests} | results
        self.assertEqual(found["builds"]["platforms"], {
            "linux-x64": {"cargo": counted("cargo 1.101.0", 3, works=2), "sr": counted("0.4.0", 3, works=2),
                          "buck2": counted("1 with Reindeer 2", None, needsRule=1),
                          "buck2WithBuildScripts": counted("1 with Reindeer 2", None, works=1)},
            "windows-x64": {"cargo": counted("cargo 1.101.0", 3, works=1), "sr": counted("0.4.0", 0, fails=1),
                            "buck2": None, "buck2WithBuildScripts": None}})
        self.assertEqual(found["builds"]["differences"], [
            {"crate": "a", "version": "1.0.0", "platform": "windows-x64",
             "results": {"cargo": "works", "sr": "fails", "buck2": None}, "reason": "sr SR5009 · a build script failed"}])
        self.assertEqual([(row["name"], row["version"]) for row in found["builds"]["projects"]], [("o/r", "0a")])
        self.assertEqual(found["performance"], {
            "revision": "0b", "date": "2026-12-25", "run": "https://runs/2", "machine": "speed-linux-x64",
            "rows": [edit | {"machine": "speed-linux-x64", "metric": "cpu", "cargo": {"low": 1, "median": 2.5, "high": 3, "runs": 3},
                             "previous": {"low": 2, "median": 2, "high": 2, "runs": 1},
                             "current": {"low": 4, "median": 4, "high": 4, "runs": 1}},
                     build | {"machine": "speed-linux-x64", "previous": {"low": 1, "median": 1, "high": 1, "runs": 1},
                              "current": {"low": 2, "median": 2, "high": 2, "runs": 1}}],
            "sizes": [{"target": "linux", "archive": 10240, "executable": 2}, {"target": "windows", "archive": 146, "executable": 4}]})
        one, five = ({"low": value, "median": value, "high": value, "runs": 1} for value in (1, 5))
        self.assertEqual(found["pullRequest"], {
            "revision": "0b", "date": "2026-12-28", "run": "https://runs/2", "machine": "pull-request-ripgrep",
            "tools": {"sr": {"commands": ["sr ci"]}},
            "defects": {"ripgrep": ["a lint"], "tokio": ["a lint"]},
            "rows": [{"machine": f"pull-request-{project}", "project": project, "workflow": "no change", "metric": "time", "sr": one,
                      "sccache": sccache} for project, sccache in (("ripgrep", None), ("tokio", five))]})
        rows = found["format"].pop("differences")
        self.assertEqual([(row["project"], row["file"]) for row in rows[:3] + rows[49:]],
                         [("part 1", "0.rs"), ("part 2", "0.rs"), ("part 1", "1.rs"), ("part 2", "24.rs")])
        self.assertEqual(found["format"], {
            "revision": "0b", "date": "2026-12-28", "run": "https://runs/3", "machine": "format", "revisions": {}, "files": 300,
            "same": 180, "rows": [],
            "options": [{"name": "hard_tabs", "fails": {"sr": 0, "cargo": 8}}, {"name": "ignore", "fails": {"sr": 0, "cargo": 3}}],
            "tools": {"sr": {"version": "0.4.0"}, "cargo": {"version": "1.12.0", "groups": {"changes": 60}}}, "capabilities": [{"name": "offline"}],
            "list": ["crate1 1.0.0", "crate2 1.0.0"]})
        self.assertEqual(found["editor"], {
            "revision": "0b", "date": "2026-12-28", "run": "https://runs/2", "machine": "editor", "rows": [],
            "requests": [answers | {"sr": {"p50": 5, "p95": 7.5, "count": 30}}]})
        self.assertIsNone(found["lint"])
        self.assertEqual(found["supplyChain"]["files"][0] | {"builder": ""}, {
            "name": "subrosa-linux.tar.gz", "bytes": 10240, "builder": "",
            "sha256": "3d163a3e60f0f0ebb07cc77fa9cf79bc2e602ff2ced2e86af39d13a5d2bcb7e7"})
        self.assertEqual(found["supplyChain"]["advisories"], {"checked": "now", "open": 0})

    def test_first_test_release(self):
        """An imported timing cannot fill the first test. A different archive or unverified repeat voids the study."""
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {"HOME": tmp}):
            root = Path(tmp)
            (root / "passes.txt").write_text("")
            args = root, root, root / "out", "0.4.0", "current", "0.3.0", "previous", "https://runs", "7", "now"
            archive = root / "subrosa-mac.tar.gz"
            with tarfile.open(archive, "w:gz") as bundle:
                binary = tarfile.TarInfo("subrosa-mac/sr")
                binary.size = 2
                bundle.addfile(binary, io.BytesIO(b"sr"))
            publish(*args)
            report = root / "out/report.json"
            self.assertIsNone(json.loads(report.read_text())["performance"])
            receipt = json.loads((root / "out/evidence.json").read_text())["supplyChain"]["files"][0]
            folder = first_test.evidence("current")
            folder.mkdir(parents=True)
            candidate = {"revision": "current", "version": "subrosa 0.4.0 (current)", "archive": archive.name,
                         "archive_sha256": "sha256:" + receipt["sha256"]}
            (folder / "binaries.json").write_text(json.dumps({"candidate": candidate}))
            host = {"model": "Mac", "cpu": "arm64", "kernel": "Darwin", "cores": "8", "memory_bytes": "17179869184"}
            (folder / "host-run.json").write_text(json.dumps(host))
            for i, name in enumerate(["cargo", "first", "repeat", "verify"], 1):
                stage = folder / name
                stage.mkdir()
                cost = {"wall_ns": 1000000 * i, "cpu_ns": 2, "peak_bytes": None, "retained_bytes": 3, "status": ["ok"]}
                for filename in ("measurement.json", "cost.json"):
                    (stage / filename).write_text(json.dumps(cost))
                if name == "cargo":
                    text = self.cargo_stream([("ripgrep", "test", "integration", "integration-0")],
                                             "    Finished test\n     Running tests/tests.rs (target/debug/deps/integration-0)\n"
                                             "test smoke ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n")
                else:
                    events = [{"type": "build", "failed": []}, {"type": "test", "status": "exit 0"},
                              {"type": "case", "package": "ripgrep", "kind": "test", "crate": "integration",
                               "name": "smoke", "outcome": "passed"},
                              {"type": "tests", "selected": 1, "unstarted": 0, "runs": 1, "filtered": 0, "ignored": 0,
                               "failed": 0, "passed": 1, "reused": int(name == "repeat"), "differed": 0, "unconfirmed": 0,
                               "matched": 1, "verified": 1, "candidates": 1}]
                    text = "\n".join(map(json.dumps, events))
                (stage / "0.stdout").write_text(text)
            publish(*args)
            data = json.loads(report.read_text())
            self.assertEqual(data["machines"], {"first-test-macos": {"cores": 8, "memory": 17179869184}})
            times = [(row["workflow"], row["current"]["median"], row["cargo"] and row["cargo"]["median"])
                     for row in data["performance"]["rows"] if row["metric"] == "time"]
            self.assertEqual(times, [("first test before import", 2, 1), ("repeat before import", 3, None),
                                     ("verify before import", 4, None)])
            (folder / "verify/0.stdout").write_text(text.replace('"verified": 1', '"verified": 0'))
            with self.assertRaisesRegex(ValueError, "verification incomplete"):
                publish(*args)
            self.assertFalse(report.exists())
            candidate["archive_sha256"] = "sha256:" + "0" * 64
            (folder / "binaries.json").write_text(json.dumps({"candidate": candidate}))
            with self.assertRaisesRegex(ValueError, "does not match the release archive"):
                publish(*args)

    def test_empty_release(self):
        """An official release with no studies has no observations. A missing job artifact is a failure instead."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            passed = root / "passes.txt"
            passed.write_text("")
            args = root, root, root / "out"
            previous = "current", "0.3.0", "previous", "https://runs", "7", "now"
            for version in ("0.3.99", "0.4.0-rc1"):
                with self.assertRaises(ValueError):
                    publish(*args, version, *previous)
            publish(*args, "0.4.0", *previous)
            self.assertEqual(json.loads((root / "out/report.json").read_text()), {
                "schema": 2, "version": "0.4.0", "machines": {}, "resolution": None, "builds": None,
                "performance": None, "editor": None, "format": None, "pullRequest": None})
            passed.write_text("8 2026-12-25T12:00:00Z builds linux 1 of 2 0123456789ab\n")
            with self.assertRaisesRegex(ValueError, "Missing summary.json"):
                publish(*args, "0.4.0", *previous)

    def test_next_release_after_cleanup(self):
        """The release command removes the output directory before each export. Its private control must survive that cleanup."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            inputs = root / "inputs"
            inputs.mkdir()
            (inputs / "passes.txt").write_text("")
            for version, revision, last, prior in (("0.4.0", "first", "0.3.0", "old"), ("0.4.1", "second", "0.4.0", "first")):
                out = root / revision
                subprocess.run([sys.executable, "-B", Path(__file__).with_name("results.py"), inputs, inputs, out, version,
                                revision, last, prior, "https://runs", "7", "now"], env=os.environ | {"HOME": tmp}, check=True)
            self.assertEqual(json.loads((out / "previous.json").read_text())["revision"], "first")
            self.assertEqual(json.loads((out / "report.json").read_text())["version"], "0.4.1")
            self.assertNotIn("first", (out / "report.json").read_text())

    def test_format_judge(self):
        """The website says how many files `sr fmt` and `cargo fmt` damage. A lost or doubled word, code that becomes a comment, or
        a changed string that the judge misses makes this wrong, and a normal form that it reads as a loss stops a correct release. Code that
        a tool copies must show, also when it is one row or moves as one block, but the spaces in a string are data. A wrong line leads the
        reader to other code, and a part of a change without a mark looks like the complete one."""
        text = b'''#[derive(Clone)]
#[derive(Copy)]
struct A;
extern "C" fn f() -> u8 {
    /* the
    sum */ one() + one()
}
const B: (char, &str) = ('b', "a
  b \\
c");
'''
        normal = b'''#[derive(Clone, Copy)]
struct A;
extern fn f() -> u8 {
    /* the
    sum */
    one() + one()
}
const B: (char, &str) = ('b', "a
  b \\
    c");
'''
        row, string = "    sum */ one() + one()", 'const B: (char, &str) = (\'b\', "a'
        for old, new, found in [(b"", b"", None), (b"sum", b"", (6, row, None)), (b" + one()", b"", (6, row, None)),
                                (b"sum", b"sum sum", (None, "", "    sum sum */")),
                                (b" */\n    one()", b" one() */", (6, row, "    sum one() */ + one()")),
                                (b"'b'", b"", (8, string, None)), (b"\n  b", b"\nb", (8, string, string))]:
            self.assertEqual(lost(text, normal.replace(old, new)), found)
        self.assertEqual(difference(text, normal, normal.replace(b"one() +", b"one()\n        +")),
                         (6, "    one() + one()", "    one()\n        + one()"))
        self.assertEqual(difference(b"a\n\n\nb\n", b"a\n\nb\n", b"a\nb\n"), (4, "\nb", "b"))
        self.assertEqual(difference(b"a(1, 2, 3, 4, 5)", b"a(1, 2, 3, 4, 5)", b"a(\n1,\n2,\n3,\n4,\n5,\n)"),
                         (1, "a(1, 2, 3, 4, 5)", "a(\n1,\n2,\n3,\n4,\n5,\n…"))
        self.assertEqual(spread(b'/* a\n b */\n\nlet c = "\nd"; /* e\n f */\nm!(\n  g\n);'),
                         b'/* a\n b */\n\n   let     c      =    "\nd";     /* e\n     f */\n     m!(\n     g\n    );')
        self.assertEqual(layout(b'f(\n  "a\n    b",\n  c)'), b'f(\n  "a\nb",\n  c)')

    def test_format_switch(self):
        """The website says how many rows the first run of `sr fmt` changes, and in how many files `cargo fmt` gave up on such a row. A wrong
        count hides a part of the change, or blames `cargo fmt` for code that it lays out. The website also says why files have no format. An
        error in the code must not count as a module that the package misses."""
        text = b"x(a,\n  b);\ny(c);\n"
        ours = {"left.rs": b"x(a, b);\ny(c);\n", "laid-out.rs": b"x(a,\n  b);\ny(\n  c,\n);\n", "same.rs": text}
        self.assertEqual(switch({"cargo": dict.fromkeys(ours, text)}, {"sr": ours}, {"cargo": dict.fromkeys(ours, b"x(a,\n     b);\ny(c);\n")}),
                         {"lines": {"all": 9, "changed": 5}, "differs": {"read": 2, "leftAlone": 1}})
        errors = ["error: couldn't find file `/a/src/b.rs`", "Error writing files: failed to resolve mod `c`: /a/c does not exist",
                  "error: cargo exceeded 120 seconds", "no error", "error: expected item, found `x`"]
        self.assertEqual(reasons(errors), {"missing": 2, "endless": 1, "silent": 1, "refused": 1})

    def test_repeated_slowdown(self):
        """A release stops for a slowdown above 10% that a second of at most three runs repeats. One noisy run or the end of the time
        must not stop it, and one good run must not hide a slowdown."""
        row = ("tokio", "one edit", "disk")
        for used, slow, left in [((110, 111), [], 1), ((111, 111, 0), [row], 1), ((111, 110, 110), [], 0), ((111, 90, 111), [row], 0),
                                 ((111, None, 111), [], 1)]:
            runs = iter(used)
            self.assertEqual(repeated(lambda _: {row: {"previous": [100], "current": [run]}} if (run := next(runs)) else {}), slow)
            self.assertEqual(len(list(runs)), left)

    def test_warning_and_blocked_export(self):
        """A warning on an equivalent export must not hide a second project's failed export."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plan = selection("migration")
            part = root / "part-migration-linux-x64-0"
            part.mkdir()
            warning = {"stage": "import", "diagnostic": {"severity": "warning", "message": "Untranslated setting"}}
            error = {"stage": "export", "diagnostic": {"severity": "error", "message": "Missing lock"}}
            rows = [
                {"project": "a 1.0.0", "imported": True, "deterministic": True, "exported": True, "equivalent": True,
                 "policy_preserved": True, "built": True, "workspaces": ["."],
                 "issues": [{"workspace": ".", "issues": [warning]}]},
                {"project": "b 2.0.0", "imported": True, "deterministic": True, "exported": False, "equivalent": False,
                 "policy_preserved": False, "built": False, "workspaces": ["."], "failed": ["."],
                 "issues": [{"workspace": ".", "issues": [error]}]},
            ]
            (part / "rows.jsonl").write_text("\n".join(map(json.dumps, rows)))
            with redirect_stdout(None), self.assertRaisesRegex(ValueError, r"b 2\.0\.0 \. · export · Missing lock$"):
                report(plan, root, root / "out")
            summary = json.loads((root / "out/summary.json").read_text())
            self.assertEqual((summary["complete"], summary["findings"], summary["migration_failures"]), (True, 2, 1))
            retained = [json.loads(line) for line in (root / "out/issues.jsonl").read_text().splitlines()]
            self.assertEqual(retained, [rows[1], rows[0]])
            text = (root / "out/summary.md").read_text(encoding="utf-8")
            self.assertLess(text.index("Missing lock"), text.index("Untranslated setting"))


if __name__ == "__main__":
    unittest.main()
