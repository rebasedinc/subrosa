"""Compare audit decisions on one Cargo lock. Never add a policy to a project."""
import json
import re
import shutil
from pathlib import Path

from benchmark_checks import EXE
from migration import AUDIT, DENY, policies, policy_changes, translate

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
        raise ValueError(f"{stage} needs one report for the selected RustSec snapshot. {stderr[-512:]}")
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

    def check(name, answer, baseline=None):
        evidence[name] = answer
        if baseline:
            before = evidence[baseline]
            changed = [k for k in before if before[k] != answer[k]]
            if changed:
                issues.append({"stage": name, "error": f"Audit differs from {baseline} in {', '.join(changed)}"})

    deny = next((name for name in DENY if name in policy), None)

    def references(prefix):
        # Detached mode ignores workspace policy and yanks. Keep its reference outside the checkout.
        registry = cargo_audit(run([*stock, "--file", lock, "--no-yanked"], Path(env["HOME"])))
        check(prefix + "registry", registry, "registry" if prefix else None)
        if AUDIT in policy:
            check(prefix + "cargo-audit", cargo_audit(run(stock, root)), "cargo-audit" if prefix else None)
        if deny:
            args = [reference / ("cargo-deny" + EXE), "--workspace", "--frozen", "--config", deny,
                    "--format", "json", "check", "--feature-depth", "0", "all"]
            check(prefix + "cargo-deny", cargo_deny(run(args, root)), "cargo-deny" if prefix else None)

    if deny:
        # Populate only this project's Cargo cache before the frozen graph check.
        args = [cargo, "metadata", "--format-version", "1", "--locked", "--all-features"]
        if run(args, root, "baseline", issues) is None:
            item["blocked"] = "baseline"
            return
        dest = Path(env["CARGO_HOME"]) / "advisory-dbs" / DATABASE
        if not dest.exists():
            shutil.copytree(database, dest)
    references("")
    check("file", audit(run([*command, "--offline", "--file", lock], root), snapshot, "file", issues), "registry")
    check("cargo", audit(run([*command, "--deny-exit-code"], root), snapshot, "cargo", issues))
    if deny or AUDIT in policy:
        tools = [evidence[k] for k in ("cargo-audit", "cargo-deny") if k in evidence]
        expected = set().union(*(t["findings"] for t in tools))
        actual = set(evidence["cargo"]["findings"])
        status = evidence.get("cargo-deny", {}).get("exit", 0) | evidence.get("cargo-audit", {}).get("exit", 0)
        if expected != actual or status != evidence["cargo"]["exit"]:
            issues.append({"stage": "cargo", "error": "Workspace policy differs from the Cargo tools",
                           "missing": sorted(expected - actual), "extra": sorted(actual - expected), "expected_exit": status})
    if (policies(root) != policy or digest(lock) != item["lock"] or (root / "Cargo.toml").read_bytes() != manifest
            or (root / "subrosa.toml").exists()):
        item["blocked"] = "cargo"
        issues.append({"stage": "cargo", "error": "The Cargo trial changed its manifest, lock or policy"})
        return
    for stage, name in (("import", "native"), ("export", "exported")):
        if not translate(root, sr, run, stage, issues):
            item["blocked"] = stage
            return
        policy_changes(root, policy, issues, stage)
        if stage == "export":
            # A native root would make the last audit read the native policy again.
            (root / "subrosa.toml").unlink()
            (root / "subrosa.lock").unlink()
        check(name, audit(run([*command, "--deny-exit-code"], root), snapshot, name, issues), "cargo")
    references("exported-")
    item["consistent"] = not any("error" in issue for issue in issues)
