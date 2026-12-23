"""Compare the Cargo view of a disposable checkout before import and after export."""
import filecmp
import json
import shutil
import tempfile
import tomllib
from collections import Counter
from pathlib import Path

from benchmark import graph


def metadata(data, tree):
    members = set(data["workspace_members"])
    result = {"members": sorted(members), "defaults": sorted(data["workspace_default_members"])}
    for package in data["packages"]:
        if package["id"] not in members:
            continue
        key = package["id"]
        for field in ("publish", "edition", "rust_version", "links", "features"):
            result[key + "/" + field] = package[field]
        for field in ("targets", "dependencies"):
            result[key + "/" + field] = sorted(package[field], key=lambda item: json.dumps(item, sort_keys=True))
    for package, (features, bindings) in graph(data, tree).items():
        result[package + "/enabled"] = features
        result[package + "/bindings"] = bindings
    return result


def differences(before, after):
    """For sorted collections, retain additions and removals with their multiplicity."""
    for field in sorted(before.keys() | after.keys()):
        left, right = before.get(field), after.get(field)
        if field in before and field in after and left == right:
            continue
        if isinstance(left, dict) and isinstance(right, dict):
            keys = {k for k in left.keys() & right.keys() if left[k] == right[k]}
            left, right = ({k: v for k, v in side.items() if k not in keys} for side in (left, right))
        elif isinstance(left, list) and isinstance(right, list) and not field.endswith("/publish"):
            a, b = (Counter(json.dumps(item, sort_keys=True) for item in side) for side in (left, right))
            left, right = ([json.loads(item) for item in side.elements()] for side in (a - b, b - a))
        yield {"field": field, "before": left, "after": right}


def workspaces(tree, cargo, run, results):
    """Ask Cargo which manifests each workspace owns. Account for every remaining manifest."""
    manifests = sorted(tree.rglob("Cargo.toml"), key=lambda p: (len(p.parts), p))
    if not manifests:
        raise ValueError("No Cargo.toml in the selected project")
    if len(manifests) == 1 and manifests[0].parent == tree:
        return [tree]
    roots, members = set(), set()
    for manifest in manifests:
        if manifest in members:
            continue
        issues = []
        try:
            data = run([cargo, "metadata", "--no-deps", "--format-version", "1"], manifest.parent, "discover", issues)
            if data is not None:
                root = Path(data["workspace_root"]).resolve()
                owned = {Path(p["manifest_path"]).resolve() for p in data["packages"]}
                if not root.is_relative_to(tree) or (manifest.parent != root and manifest.resolve() not in owned):
                    raise ValueError("Cargo did not identify a workspace in the checkout for this manifest")
                roots.add(root)
                members.update(owned)
                members.add(root / "Cargo.toml")
                continue
        except (OSError, ValueError, KeyError) as error:
            issues.append({"stage": "discover", "error": str(error)})
        results.append({"workspace": manifest.parent.relative_to(tree).as_posix(), "unavailable": True, "issues": issues})
    return sorted(roots)


AUDIT = ".cargo/audit.toml"
DENY = ("deny.toml", ".deny.toml", ".cargo/deny.toml", ".config/deny.toml")


def policies(root):
    return {name: (root / name).read_bytes() for name in (*DENY, AUDIT) if (root / name).is_file()}


def policy_changes(root, original, issues, stage):
    """A tool configuration alone cannot authorize a new mandatory check."""
    current = policies(root)
    changed = sorted(k for k in original.keys() | current.keys() if original.get(k) != current.get(k))
    if changed:
        issues.append({"stage": stage, "error": "Changed policy files", "files": changed})
    if stage == "import":
        if any(i.get("diagnostic", {}).get("code") == "SR3003" for i in issues):
            issues.append({"stage": stage, "error": "A Cargo setting needs review before migration"})
        policy = tomllib.loads((root / "subrosa.toml").read_text(encoding="utf-8")).get("policy", {})
        supply = policy.get("supply-chain", {})
        if "supply-chain" in policy.get("required", []):
            issues.append({"stage": stage, "error": "Import requires a supply-chain check", "scope": supply.get("scope")})
        saved = {name: text.encode() for name, text in supply.get("cargo-policy", {}).items()}
        if saved != original:
            issues.append({"stage": stage, "error": "Native policy does not preserve the Cargo policy text",
                               "original": sorted(original), "saved": sorted(saved)})


def translate(root, sr, run, stage, issues):
    command, manifest = (["import"], "subrosa.toml") if stage == "import" else (["export", "--locked"], "Cargo.toml")
    events = run([*sr, "--format", "json", *command], root, stage, issues)
    if events is None:
        return False
    if not any(e.get("type") == stage and e.get("file") == manifest for e in events) or not (root / manifest).is_file():
        raise ValueError(f"Missing {manifest} in the {stage} result")
    return True


def changed_files(tree, twin):
    """Compare native and Cargo documents, including independent locks and member manifests."""
    def files(base):
        return {p.relative_to(base) for p in base.rglob("*")
                if (p.suffix in (".toml", ".lock") or p.name in ("rust-toolchain", "config"))
                and ".git" not in p.relative_to(base).parts and p.is_file()}

    left, right = files(tree), files(twin)
    return sorted(p.as_posix() for p in left | right
                  if p not in left or p not in right or not filecmp.cmp(tree / p, twin / p, shallow=False))


def diagnostics(issues, tree):
    return json.dumps(issues).replace(json.dumps(str(tree))[1:-1], "<root>")


def migrate(tree, root, cargo, sr, run, item):
    issues = item["issues"]
    args = [cargo, "metadata", "--format-version", "1", "--all-features", "--locked"]
    original = run(args, root, "baseline", issues)
    policy = policies(root)
    with tempfile.TemporaryDirectory(dir=tree.parent) as temp:
        twin = shutil.copytree(tree, Path(temp) / "repeat", symlinks=True)
        second = twin / root.relative_to(tree)
        repeat = [*sr, "--set", f"store={temp}/store"]
        for stage in ("import", "export"):
            first, other = [], []
            accepted = translate(root, sr, run, stage, first)
            repeated = translate(second, repeat, run, stage, other)
            issues.extend(first)
            item["imported" if stage == "import" else "exported"] = accepted
            changed = changed_files(tree, twin)
            if changed or accepted != repeated or diagnostics(first, tree) != diagnostics(other, twin):
                issues.append({"stage": stage, "error": "The clean repeats differ", "files": changed, "repeat": other})
                return
            if not accepted:
                return
            policy_changes(root, policy, issues, stage)
            if stage == "import":
                item["deterministic"] = True
    item["policy_preserved"] = not any("error" in i for i in issues)
    exported = run(args, root, "read export", issues)
    if original is None or exported is None:
        return
    changes = list(differences(metadata(original, root), metadata(exported, root)))
    item["equivalent"] = not changes
    if changes:
        issues.append({"stage": "compare", "changes": changes})
