"""Compare the audits of one Cargo lock. `sr` can report more than the Cargo tools, because it reads each package of a lock.
It must miss no finding about a package. Never add a policy to a project."""
import json
import re
import shutil
from pathlib import Path

from benchmark_checks import EXE
from migration import AUDIT, DENY, baseline, policies, policy_changes, review, translate

# cargo-deny 0.22.3 names its default database by the hash of its URL.
DATABASE = "advisory-db-3157b0e258782691"
RULES = {"rejected": "license", "duplicate": "duplicates", "denied-duplicates": "duplicates",
         "banned": "denied-package", "wildcard": "wildcards", "build-script-not-allowed": "build-script",
         "parse-error": "license-parse", "gather-failure": "license-file", "source-not-allowed": "unknown-git",
         "unused-allowed-licenses": "license-not-encountered", "unused-advisories": "advisory-not-detected",
         "unused-licenses": "license-exception-not-encountered"}


def finding(name, version, rule, severity):
    if rule == "unlicensed" and severity == "error":
        rule = "license"
    return name, version, RULES.get(rule, rule), severity


def cargo_audit(result):
    status, text, stderr = result
    if not text or status not in (0, 1):
        raise ValueError(f"Cargo Audit exited {status}. {stderr[-1024:]}")
    report = json.loads(text)
    vulnerabilities = report["vulnerabilities"]
    if vulnerabilities["count"] != len(vulnerabilities["list"]) or not report["database"]["advisory-count"]:
        raise ValueError("Incomplete Cargo Audit report")
    findings = []
    for level, rows in [("error", vulnerabilities["list"]), *(("warning", v) for v in report["warnings"].values())]:
        for row in rows:
            package = row["package"]
            rule = (row.get("advisory") or {}).get("id") or row["kind"]
            findings.append(finding(package["name"], package["version"], rule, level))
    if (vulnerabilities["count"] and not status) or (status and not findings):
        raise ValueError("Cargo Audit exit status contradicts its findings")
    return {"exit": status, "findings": sorted(findings)}


def cargo_deny(result):
    status, _, stderr = result
    if status == 101:
        raise ValueError(f"Cargo Deny crashed. {stderr[-1024:]}")
    events = [json.loads(line) for line in stderr.splitlines() if line]
    summaries = [e["fields"] for e in events if e["type"] == "summary"]
    if len(summaries) != 1:
        raise ValueError(f"Missing Cargo Deny summary. {stderr[-1024:]}")
    checks = ("advisories", "bans", "licenses", "sources")
    expected = sum(1 << i for i, name in enumerate(checks) if summaries[0][name]["errors"])
    if status != expected:
        raise ValueError(f"Cargo Deny returned {status}, expected {expected}")
    findings = []
    for event in events:
        fields = event["fields"]
        if event["type"] != "diagnostic" or fields["severity"] not in ("error", "warning"):
            continue
        # cargo-deny checks the versions of a crate at the same time. The last one to end decides about this warning.
        if fields["code"] == "allowed-crate-without-build-script":
            continue
        rule = (fields.get("advisory") or {}).get("id", fields["code"])
        packages = [g["Krate"] for g in fields.get("graphs", []) if "Krate" in g]
        subject = fields["message"]
        if rule == "license-not-encountered":
            subject = fields["labels"][0]["span"]
        for package in packages or [{"name": subject, "version": ""}]:
            findings.append(finding(package["name"], package["version"], rule, fields["severity"]))
    if bool(status) != any(f[-1] == "error" for f in findings):
        raise ValueError("Missing or inconsistent Cargo Deny diagnostics")
    return {"exit": status, "findings": sorted(findings)}


def audit(result, snapshot, stage, issues):
    status, text, stderr = result
    events = [json.loads(line) for line in text.splitlines() if line]
    reports = [e for e in events if e["type"] == "supply-chain"]
    findings = []
    for event in events:
        if event["type"] != "diagnostic":
            continue
        issues.append({"stage": stage, "diagnostic": event})
        match = re.fullmatch(r"package `(.+?)` violates `(.+?)`", event["message"])
        if event["code"] == "SR6020" and match:
            name, _, versions = match[1].partition(" ")
            for version in versions.split(", "):
                findings.append(finding(name, version, match[2], event["severity"]))
        else:
            findings.append(finding(event["message"], "", event["code"], event["severity"]))
    if len(reports) != 1 or reports[0]["snapshot"] != snapshot:
        cause = next((f"{f[2]} {f[0]}" for f in findings if f[3] == "error" and not f[1]), stderr[-512:])
        raise ValueError(f"{stage} gave no report for the selected RustSec snapshot. {cause}")
    if not 0 <= status <= 15 or bool(status) != any(f[-1] == "error" for f in findings):
        raise ValueError(f"{stage} exit status contradicts its diagnostics")
    return {"exit": status, "findings": sorted(findings), "packages": reports[0]["packages"]}


def supply_chain(root, cargo, sr, run, item, env, plan, digest):
    reference, snapshot = Path(plan["reference"]), plan["snapshot"]
    issues, evidence = item["issues"], item["audits"]
    policy = policies(root)
    lock = root / "Cargo.lock"
    manifest = (root / "Cargo.toml").read_bytes()
    database = reference / DATABASE
    stock = [reference / ("cargo-audit" + EXE), "audit", "--db", database, "--no-fetch", "--json"]
    command = [*sr, "--format", "json", "audit"]
    deny = next((name for name in DENY if name in policy), None)

    def keep(name, answer, baseline=None):
        evidence[name] = answer
        changed = [k for k, v in evidence.get(baseline, answer).items() if v != answer[k]]
        if changed:
            issues.append({"stage": name, "error": f"The audit differs from {baseline} in {', '.join(changed)}"})

    def missed(stage, *tools):
        found = {(*item, level) for *item, level in evidence[stage]["findings"]}
        # An error of `sr` covers a warning. A finding without a version is about the configuration of a Cargo tool.
        found |= {(*item, "warning") for *item, level in found if level == "error"}
        lost = {f for tool in tools for f in evidence.get(tool, {}).get("findings", ()) if f[1]} - found
        if lost:
            issues.append({"stage": stage, "error": "`sr audit` misses findings of the Cargo tools", "missing": sorted(lost)})

    def references(prefix):
        # Detached mode ignores workspace policy and yanks. Keep its reference outside the checkout.
        keep(prefix + "registry", cargo_audit(run([*stock, "--file", lock, "--no-yanked"], Path(env["HOME"]))), "registry")
        if AUDIT in policy:
            keep(prefix + "cargo-audit", cargo_audit(run(stock, root)), "cargo-audit")
        if deny:
            args = [reference / ("cargo-deny" + EXE), "--workspace", "--frozen", "--config", deny,
                    "--format", "json", "check", "--feature-depth", "0", "all"]
            keep(prefix + "cargo-deny", cargo_deny(run(args, root)), "cargo-deny")

    def decide(stage):
        """The decision of the workspace policy. An exception that waits for a person stops the audit of Cargo files."""
        result = run([*command, "--deny-exit-code"], root)
        errors = {event["code"] for event in map(json.loads, result[1].splitlines()) if event.get("severity") == "error"}
        if stage != "native" and errors == {"SR3003"}:
            return
        keep(stage, audit(result, snapshot, stage, issues), "cargo" if stage == "native" else "native")
        missed(stage, "cargo-audit", "cargo-deny")

    # This also fills the Cargo home of the project before the frozen graph check.
    if baseline(root, cargo, run, item) is None:
        return
    if deny:
        # A project can name the place of the older versions of cargo-deny.
        for place in ("advisory-dbs", "advisory-db"):
            shutil.copytree(database, Path(env["CARGO_HOME"]) / place / DATABASE, dirs_exist_ok=True)
    references("")
    keep("file", audit(run([*command, "--offline", "--file", lock], root), snapshot, "file", issues))
    missed("file", "registry")
    decide("cargo")
    if (policies(root) != policy or digest(lock) != item["lock"] or (root / "Cargo.toml").read_bytes() != manifest
            or (root / "subrosa.toml").exists()):
        raise ValueError("The Cargo trial changed its manifest, lock or policy")
    for stage, name in (("import", "native"), ("export", "exported")):
        if not translate(root, sr, run, stage, issues):
            return
        policy_changes(root, policy, issues, stage)
        if stage == "import":
            review(root)
        else:
            # A native root would make the last audit read the native policy again.
            (root / "subrosa.toml").unlink()
            (root / "subrosa.lock").unlink()
        decide(name)
    references("exported-")
    item["consistent"] = not any("error" in issue for issue in issues)
