"""Compare the Cargo view of a disposable checkout before import and after export. Then build the imported project."""
import ctypes
import filecmp
import json
import os
import re
import shutil
import sys
import tempfile
import tomllib
from collections import Counter
from pathlib import Path

from benchmark import graph

REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def records(text):
    """The JSON record of each line. A record can hold a character such as U+2028, which `splitlines` takes for the end of a line."""
    return [json.loads(line) for line in text.split("\n") if line]


def declared(package):
    """What the manifest of a member means for Cargo. Two forms with one meaning are equal here, and so is each change that the
    import names in a warning (SR3002, SR3004): a member that gets the `rust-version` of its workspace, a required feature of a
    dependency, and a dependency of a package on itself."""
    targets, dependencies = [], []
    for target in package["targets"]:
        needed = [feature for feature in target.get("required-features", ()) if "/" not in feature]
        # The export writes a fuzz target as `cargo fuzz init` does: Cargo neither tests nor documents it.
        fuzz = {"test": None, "doc": None} if (package["metadata"] or {}).get("cargo-fuzz") else {}
        targets.append(target | fuzz | {"required-features": needed})
    for dependency in package["dependencies"]:
        # Cargo repeats a feature that a workspace and its member both name, and a name that `package` repeats.
        rename = dependency["rename"] if dependency["rename"] != dependency["name"] else None
        path = dependency.get("path")
        # A path beside a version is a dependency on the registry. The bindings hold the package that this checkout takes.
        source = REGISTRY if path and dependency["req"] != "*" else dependency["source"] or path
        if path != str(Path(package["manifest_path"]).parent):
            features = sorted(set(dependency["features"]))
            dependencies.append(dependency | {"rename": rename, "path": None, "source": source, "features": features})
    return {field: package[field] for field in ("publish", "edition", "links")} | {
        # Cargo also repeats an entry that a feature names two times.
        "features": {name: sorted(set(entries)) for name, entries in package["features"].items()},
        "targets": sorted(targets, key=lambda item: json.dumps(item, sort_keys=True)),
        "dependencies": sorted(dependencies, key=lambda item: json.dumps(item, sort_keys=True))}


def metadata(data, tree):
    members = set(data["workspace_members"])
    result = {"members": sorted(members), "defaults": sorted(data["workspace_default_members"])}
    for package in data["packages"]:
        if package["id"] not in members:
            continue
        result |= {f"{package['id']}/{field}": value for field, value in declared(package).items()}
    for package, (features, bindings) in graph(data, tree).items():
        result[package + "/enabled"] = features
        result[package + "/bindings"] = [binding for binding in bindings if binding[1] != package]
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
        item = {"workspace": manifest.parent.relative_to(tree).as_posix(), "issues": []}
        try:
            data = run([cargo, "metadata", "--no-deps", "--format-version", "1"], manifest.parent, "discover", item["issues"])
            if data is not None:
                root = Path(data["workspace_root"]).resolve()
                owned = {Path(p["manifest_path"]).resolve() for p in data["packages"]}
                if not root.is_relative_to(tree) or (manifest.parent != root and manifest.resolve() not in owned):
                    raise ValueError("Cargo did not identify a workspace in the checkout for this manifest")
                roots.add(root)
                members.update(owned)
                members.add(root / "Cargo.toml")
                continue
            item["refused"] = True
        except (OSError, ValueError, KeyError) as error:
            item["unavailable"] = True
            item["issues"].append({"stage": "discover", "error": str(error)})
        results.append(item)
    return sorted(roots)


def twin(tree, path):
    """A second checkout in a moment. Its files are links, because `sr` and Cargo replace a manifest and never write into one.
    A link takes 1 ms on macOS, so there the file system clones the directory."""
    if sys.platform != "darwin":
        return shutil.copytree(tree, path, symlinks=True, copy_function=os.link)
    if ctypes.CDLL(None, use_errno=True).clonefile(os.fsencode(tree), os.fsencode(path), 0):
        raise OSError(ctypes.get_errno(), f"Cannot clone {tree}")
    return path


def baseline(root, cargo, run, item):
    """What Cargo reads before the import. It refuses a workspace whose lock is older than its manifests, and that says
    nothing about `sr`. Each other error can be a fault of the network, so it leaves no verdict."""
    args = [cargo, "metadata", "--format-version", "1", "--all-features", "--locked"]
    data = run(args, root, "baseline", item["issues"])
    if data is None:
        if not any("--locked was passed" in issue["diagnostic"]["message"] for issue in item["issues"]):
            raise ValueError("Cargo did not read the workspace")
        item["refused"] = True
    return data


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
        policy = tomllib.loads((root / "subrosa.toml").read_text(encoding="utf-8")).get("policy", {})
        supply = policy.get("supply-chain", {})
        if "supply-chain" in policy.get("required", []):
            issues.append({"stage": stage, "error": "Import requires a supply-chain check", "scope": supply.get("scope")})
        saved = {name: text.encode() for name, text in supply.get("cargo-policy", {}).items()}
        if saved != original:
            issues.append({"stage": stage, "error": "Native policy does not preserve the Cargo policy text",
                               "original": sorted(original), "saved": sorted(saved)})


def review(root):
    """Do the part of a person: give each imported exception of a policy a reason and an end. `sr export` waits for them."""
    manifest = root / "subrosa.toml"
    text = re.sub(r"imported from [\w./-]+\. Review before use", "reviewed", manifest.read_text(encoding="utf-8"))
    manifest.write_text(text.replace("expires = 1970-01-01", "expires = 2099-12-31"), encoding="utf-8", newline="\n")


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


def same_errors(issues):
    """A machine without a native library builds a project with neither tool, so Cargo can excuse `sr`. It must give the same
    errors, because a full disk also stops it. The tools start different linkers, and `SR5003` only counts the errors."""
    found = {"build": set(), "cargo": set()}
    for issue in issues:
        problem = issue.get("diagnostic", {})
        if issue["stage"] in found and problem.get("severity") == "error" and problem.get("code") != "SR5003":
            found[issue["stage"]].add(re.sub("^linking with .*", "linking failed", problem["message"]))
    return set() < found["build"] <= found["cargo"]


def migrate(tree, root, cargo, sr, run, item, plan):
    issues = item["issues"]
    original = baseline(root, cargo, run, item)
    if original is None:
        return
    policy = policies(root)
    with tempfile.TemporaryDirectory(dir=tree.parent) as temp:
        other_tree = twin(tree, Path(temp) / "repeat")
        second = other_tree / root.relative_to(tree)
        repeat = [*sr, "--set", f"store={temp}/store"]
        for stage in ("import", "export"):
            first, other = [], []
            accepted = translate(root, sr, run, stage, first)
            repeated = translate(second, repeat, run, stage, other)
            issues.extend(first)
            item["imported" if stage == "import" else "exported"] = accepted
            changed = changed_files(tree, other_tree)
            if changed or accepted != repeated or diagnostics(first, tree) != diagnostics(other, other_tree):
                issues.append({"stage": stage, "error": "The clean repeats differ", "files": changed, "repeat": other})
                return
            if not accepted:
                return
            policy_changes(root, policy, issues, stage)
            if stage == "import":
                item["deterministic"] = True
                review(root)
                review(second)
    item["policy_preserved"] = not any("error" in i for i in issues)
    # The agent run of the migration skill counts until these files change.
    # Each file of a twin has a new change time, and Git would read them all again.
    run(["git", "-c", "core.trustctime=false", "-c", "core.checkStat=minimal", "add", "--all", "--force"], tree)
    item["tree"] = run(["git", "write-tree"], tree)[1]
    exported = run([cargo, "metadata", "--format-version", "1", "--all-features", "--locked"], root, "read export", issues)
    if exported is None:
        return
    changes = list(differences(metadata(original, root), metadata(exported, root)))
    item["equivalent"] = not changes
    if changes:
        issues.append({"stage": "compare", "changes": changes})
    build = [*sr, "--format", "json", "build", "--locked", *(["--plan"] if plan else [])]
    item["built"] = run(build, root, "build", issues) is not None
    if not item["built"] and not plan:
        run([cargo, "build", "--locked", "--keep-going", "--message-format=json"], root, "cargo", issues)
        item["built"] = same_errors(issues)
