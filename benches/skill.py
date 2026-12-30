"""Check the migration skill against this `sr`. Each command that its files name must exist, with its options. The commands of
the procedure must also work in a real repository. `check` asks if the last agent run still counts."""
import json
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from benchmark_checks import ROOT
from migration import twin
from project_worker import ENV, SR, XTASK, checkout, execute

SKILL = ROOT / "skills/subrosa-migrate"
# The Git reference of the last agent run that passed. It stays in the repository of the release Mac.
RECORD = "refs/skill"
PROJECT = "github:BurntSushi/ripgrep"
# The commands of SKILL.md in an order that one checkout allows. The last one replaces `sr import`, so it has its own checkout.
STEPS = ("help <command>", "explain <code>", "--format json --version", "skill install", "--format json import --check",
         "build", "--format json test", "import", "export", "check", "ci --locked", "fix", "clean",
         "--format json report <code>", "import --apply-fixes")


def inputs():
    """What decides an agent run: the skill, and each file that an import and an export write in the pinned repositories."""
    # Only the Linux imports decide whether the skill needs another run.
    parts = sorted((ROOT / "target/dist/results").glob("*/migrate x86_64-unknown-linux-gnu */**/trees.txt"))
    if not parts or execute(["git", "status", "--porcelain", SKILL]):
        raise ValueError("Commit the skill and start `cargo xtask release` first. It collects the results of the migration check")
    skill = f"skill {execute(['git', 'rev-parse', 'HEAD:skills/subrosa-migrate'])}\n"
    return skill + "".join(part.read_text(encoding="utf-8") for part in parts)


def record(covered, out):
    """Keep the inputs of an agent run that passed, with its models and its test results."""
    file = out / "record.txt"
    models = sorted({model for turn in json.loads((out / "agent.json").read_text(encoding="utf-8")) for model in turn["models"]})
    file.write_text(f"{covered}{' '.join(models)}\n{(out / 'builds.jsonl').read_text(encoding='utf-8')}", encoding="utf-8")
    execute(["git", "update-ref", RECORD, execute(["git", "hash-object", "-w", file])])


def check():
    held = subprocess.run(["git", "cat-file", "blob", RECORD], cwd=ROOT, capture_output=True, text=True).stdout.splitlines()
    changed = dict.fromkeys(line.split()[0] for line in inputs().splitlines() if line not in held)
    if changed:
        sys.exit("The last agent run of the migration skill does not cover this release. These inputs changed: " + ", ".join(changed)
                 + "\nRun `cargo xtask skill` with one of the repositories")


def exists(command, surface):
    """Whether `sr` has the command and each of its options. A word after the last subcommand is an argument."""
    node, options, value = {"subcommands": surface["commands"], "options": surface["global_options"]}, {}, False
    for word in command.split(" > ")[0].split():
        options |= {name: option for option in node["options"] for name in (f"--{option['long']}", f"-{option['short']}")}
        if value:
            value = False
        elif word.startswith("-"):
            if word not in options:
                return False
            value = options[word]["value"] is not None
        elif node["subcommands"]:
            node = next((child for child in node["subcommands"] if child["name"] == word), None)
            if node is None:
                return False
    return True


def main():
    surface = json.loads(execute([SR, "debug", "surface"]))
    for page in sorted(SKILL.rglob("*.md")):
        commands = set(re.findall(r"`sr ([^`\n]+)`", page.read_text(encoding="utf-8")))
        unknown = sorted(command for command in commands if not exists(command, surface))
        if unknown:
            raise ValueError(f"{page.relative_to(ROOT)} names commands that `sr` does not have: {unknown}")
        if page.name == "SKILL.md" and commands != set(STEPS):
            raise ValueError(f"{page.relative_to(ROOT)} and this program differ in {sorted(commands ^ set(STEPS))}")
    selection = execute([XTASK, "compat", "select", "pinned"]).splitlines()
    repository, commit = next(line.removeprefix("github:").split()[:2] for line in selection if line.startswith(PROJECT))
    sysroot = execute(["rustc", "--print", "sysroot"])
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp).resolve()
        tree = work / "project"
        checkout(f"https://github.com/{repository}.git", commit, tree)
        fresh = twin(tree, work / "fresh")
        (work / "home").mkdir()
        env = {k: v for k, v in ENV.items() if not k.startswith(("CARGO_", "RUSTUP_"))}
        env |= {"HOME": str(work / "home"), "USERPROFILE": str(work / "home")}
        sr = [SR, "--set", f"store={work / 'store'}", "--set", f"toolchains.stable={sysroot}"]
        for step in STEPS:
            began = time.monotonic()
            words = step.replace("<command>", "import").replace("<code>", "SR3003").split()
            try:
                execute([*sr, *words], fresh if step == STEPS[-1] else tree, env=env)
            except RuntimeError as error:
                raise RuntimeError(f"`sr {step}` of the migration skill fails in {repository}. {error}") from error
            print(f"   sr {step}: {time.monotonic() - began:.1f} s", flush=True)


if __name__ == "__main__":
    check() if sys.argv[1:] == ["check"] else main()
