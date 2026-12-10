"""Prepare independent lock updates. Only the publish job receives write permission."""

import json
import os
import re
import subprocess
import sys
from pathlib import Path


def run(*args, capture=False):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE if capture else None,
                          text=True, timeout=300).stdout


def output(key, value):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as stream:
        print(f"{key}={json.dumps(value, separators=(',', ':'))}", file=stream)


def plan(groups):
    if not isinstance(groups, dict):
        sys.exit("Expected a JSON object of update groups")
    packages = json.loads(run("sr", "update", "--list", capture=True))
    remaining = {name for name, issues in packages.items() if not issues}
    proposals = []
    for name, members in groups.items():
        if not re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,62}", name) or name == "other":
            sys.exit(f"Invalid update group: {name}")
        if not isinstance(members, list) or not all(isinstance(p, str) for p in members):
            sys.exit(f"Expected a list of package names for {name}")
        selected = sorted(remaining.intersection(members))
        if selected:
            proposals.append({"key": "group-" + name, "packages": selected})
            remaining.difference_update(selected)
    if remaining:
        proposals.append({"key": "group-other", "packages": sorted(remaining)})
    for issue in sorted({issue for issues in packages.values() for issue in issues}):
        proposals.append({"key": issue, "advisory": issue})
    if len(proposals) > 256:
        sys.exit("GitHub accepts at most 256 update groups per run")
    output("matrix", {"include": proposals})


def prepare(group, patch):
    if "advisory" in group:
        run("sr", "update", "--advisory", group["advisory"])
    else:
        # An empty package list would also update the toolchain.
        packages = group["packages"]
        if not packages:
            sys.exit("The update group has no package")
        run("sr", "update", "--", *packages)
    if run("git", "ls-files", "--", "Cargo.lock", capture=True).strip():
        run("sr", "export", "--locked")
    with patch.open("wb") as stream:
        subprocess.run(["git", "diff", "--binary", "--no-ext-diff", "HEAD", "--",
                        "subrosa.lock", ":(top,glob)subrosa.*.lock", "Cargo.lock"],
                       stdout=stream, check=True, timeout=60)
    output("changed", bool(patch.stat().st_size))


def publish(group, patch):
    base = os.environ["BASE_BRANCH"]
    head = os.environ["GITHUB_SHA"]
    key = group["key"]
    if not re.fullmatch(r"(group-[a-z0-9][a-z0-9_-]{0,62}|RUSTSEC-[0-9]{4}-[0-9]+)", key):
        sys.exit("Invalid update branch")
    branch = "sr-updates/" + key
    title = "Update dependencies for " + key
    remote = run("git", "ls-remote", "--heads", "origin", "refs/heads/" + base,
                 "refs/heads/" + branch, capture=True)
    refs = dict(line.split()[::-1] for line in remote.splitlines())
    if refs.get("refs/heads/" + base) != head:
        sys.exit("The default branch moved. Run the scheduled update again.")
    ref = "refs/heads/" + branch
    old = refs.get(ref, "")
    run("git", "apply", "--index", "--whitespace=error", str(patch))
    tree = run("git", "write-tree", capture=True).strip()
    parents = ["-p", head]
    if old:
        run("git", "fetch", "--quiet", "--depth=1", "origin", ref)
        if run("git", "rev-parse", "FETCH_HEAD", capture=True).strip() != old:
            sys.exit("The update branch moved during publication")
        marker = run("git", "show", "-s", "--format=%ae%n%s", old, capture=True).splitlines()
        if marker != ["41898282+github-actions[bot]@users.noreply.github.com", title]:
            sys.exit("The update branch contains another author's commit")
        parents.extend(["-p", old])
    if not old or run("git", "show", "-s", "--format=%T", old, capture=True).strip() != tree:
        for field, value in [("name", "github-actions[bot]"), ("email", "41898282+github-actions[bot]@users.noreply.github.com")]:
            run("git", "config", "user." + field, value)
        commit = run("git", "commit-tree", tree, *parents, "-m", title, capture=True).strip()
        run("git", "push", "origin", commit + ":" + ref)
    open_prs = run("gh", "pr", "list", "--base", base, "--head", branch,
                   "--state", "open", "--json", "number", capture=True)
    if not json.loads(open_prs):
        run("gh", "pr", "create", "--base", base, "--head", branch, "--title", title,
            "--body", "Subrosa updated the native locks. The affected CI checks passed.")


if __name__ == "__main__":
    mode = sys.argv[1]
    if (os.environ["GITHUB_EVENT_NAME"] not in ("schedule", "workflow_dispatch")
            or os.environ["GITHUB_REF"] != "refs/heads/" + os.environ["BASE_BRANCH"]):
        sys.exit("Dependency updates require the default branch and a schedule or manual run")
    group = json.loads(os.environ["UPDATE_INPUT"])
    patch = Path(os.environ["RUNNER_TEMP"]) / "subrosa-update.patch"
    if mode == "plan":
        plan(group)
    elif mode == "prepare":
        prepare(group, patch)
    elif mode == "publish":
        publish(group, patch)
    else:
        sys.exit(f"Unknown dependency update mode: {mode}")
