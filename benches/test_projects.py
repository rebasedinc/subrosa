"""Exercise the batches and the report of a comparison."""
import gzip
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from datetime import date, timedelta
from pathlib import Path

from migration import changed_files, policy_changes, same_errors
from project_report import assigned, collect, label, report, verdict
from projects import batches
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
        """An exception excuses one workspace until its last day. It hides no other failure, and no failure after that day."""
        day = date(2027, 1, 31)
        entries = [{"project": "a/b", "workspace": "fuzz", "cause": "SR1003.", "until": day}]
        items = [{"workspace": ".", "built": True}, {"workspace": "fuzz", "unavailable": True},
                 {"workspace": "tools", "built": False}]
        row = {"project": "github:a/b 0123456 plan"}
        for today, failed, unavailable in ((day, ["tools"], False), (day + timedelta(1), ["fuzz", "tools"], True)):
            verdict(row, items, ("built",), entries, today)
            self.assertEqual((row["failed"], row["unavailable"]), (failed, unavailable))

    def test_build_judge(self):
        """Cargo excuses a failed build of `sr` only with the same errors. A full disk stopped Cargo too, which hid `SR5011`."""
        def error(stage, message, code=""):
            return {"stage": stage, "diagnostic": {"severity": "error", "code": code, "message": message}}

        count = error("build", "build failed · 1 crate had errors (example-diesel-postgres)", "SR5003")
        link = error("build", "linking with `sr.exe` failed: exit code: 1")
        nested = error("build", "the build script of `proc-macro-test` runs a nested build of Cargo", "SR5011")
        same = error("cargo", "linking with `link.exe` failed: exit code: 1181")
        full = error("cargo", "failed to write `full.rmeta`: Disk quota exceeded (os error 122)")
        for issues, excused in (([count, link, same, full], True), ([count, link, full], False), ([nested, link, same], False),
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
            first = json.dumps({"project": "a 1.0.0", "cargo": "failed", "sr": "pass", "lock": LOCK, "issues": [problem]}) + "\n"
            path = part / "rows.jsonl"
            path.write_text(first)
            result = collect(plan, jobs, root, root / "out")
            self.assertFalse(result["complete"])
            self.assertEqual(result["missing"], ["b 2.0.0"])
            self.assertEqual((root / "out/results.csv").read_text(), f"project,cargo,sr,lock\na 1.0.0,failed,pass,{LOCK}\n")
            path.write_text(first + first)
            with self.assertRaisesRegex(ValueError, "Duplicate"):
                collect(plan, jobs, root, root / "out")

    def test_build_signal(self):
        """The summary must separate a Subrosa failure from an unavailable baseline."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plan = selection("build")
            part = root / "part-build-linux-x64-0"
            part.mkdir()
            problem = {"stage": "sr", "diagnostic": {"severity": "error", "message": "compiler error"}}
            first = {"project": "a 1.0.0", "cargo": "pass", "sr": "failed", "lock": LOCK, "issues": [problem]}
            second = {"project": "b 2.0.0", "cargo": "timeout", "sr": "pass", "unavailable": True,
                      "issues": [{"stage": "cargo", "error": "deadline"}]}
            (part / "rows.jsonl").write_text(json.dumps(first) + "\n" + json.dumps(second))
            with redirect_stdout(None), self.assertRaisesRegex(ValueError, "Incomplete comparison"):
                report(plan, root, root / "out")
            summary = json.loads((root / "out/summary.json").read_text())
            self.assertEqual((summary["complete"], summary["findings"], summary["cargo_only"]), (False, 2, 1))
            self.assertEqual(summary["results"]["build-linux-x64"]["unavailable"], ["b 2.0.0"])

    def test_resolution_evidence(self):
        """A complete summary cannot stand in for a lost graph difference."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            part = root / "part-resolution-linux-x64-0"
            part.mkdir()
            (part / "summary.json").write_text(json.dumps({
                "selected": 1, "completed": 1, "complete": True, "counts": {"other versions": 1}}))
            with gzip.open(part / "differences.jsonl.gz", "wt") as stream:
                stream.write("")
            with self.assertRaisesRegex(ValueError, "findings disagree"):
                collect({"projects": []}, batches("resolution", "linux-x64", 0), root, root / "out")

    def test_resolution_identity(self):
        """A repeated or foreign root must not replace another difference of the same class."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plan = selection("resolution")
            part = root / "part-resolution-linux-x64-0"
            part.mkdir()
            (part / "summary.json").write_text(json.dumps({
                "selected": 2, "completed": 2, "complete": True, "counts": {"cargo fails": 2}}))
            for other in ("a 1.0.0", "c 1.0.0"):
                with gzip.open(part / "differences.jsonl.gz", "wt") as stream:
                    for project in ("a 1.0.0", other):
                        print(json.dumps({"root": project, "class": "cargo fails", "cargo_error": "bad lock",
                                          "sr_error": None}), file=stream)
                with self.assertRaisesRegex(ValueError, "unexpected resolution root"):
                    collect(plan, plan["jobs"], root, root / "out")
            with gzip.open(part / "differences.jsonl.gz", "wt") as stream:
                print(json.dumps({"root": "a 1.0.0", "class": "cargo fails", "cargo_error": None,
                                  "sr_error": "wrong tool"}), file=stream)
            with self.assertRaisesRegex(ValueError, "inconsistent resolution error"):
                collect(plan, plan["jobs"], root, root / "out")

    def test_build_evidence(self):
        """Two successful tools still need a lock digest."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plan = selection("build")
            self.assertEqual(label(plan), "build_top-2_linux-x64_1234567")
            part = root / "part-build-linux-x64-0"
            part.mkdir()
            rows = [{"project": p, "cargo": "pass", "sr": "pass", "issues": []} for p in plan["projects"]]
            (part / "rows.jsonl").write_text("\n".join(map(json.dumps, rows)))
            with self.assertRaisesRegex(ValueError, "lock digest"):
                collect(plan, plan["jobs"], root, root / "out")
            (part / "rows.jsonl").write_text("\n".join(json.dumps(r | {"lock": LOCK}) for r in rows))
            with redirect_stdout(None):
                report(plan, root, root / "out")
            summary = json.loads((root / "out/summary.json").read_text())
            self.assertNotIn("migration_failures", summary)
            self.assertEqual(summary["results"]["build-linux-x64"]["files"], ["results.csv"])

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
