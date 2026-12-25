"""Check the migration skill against this `sr`. Each command that its files name must exist, with its options. The commands of
the procedure must also work in a real repository."""
import json
import re
import tempfile
import time
from pathlib import Path

from benchmark_checks import ROOT
from migration import twin
from project_worker import ENV, SR, XTASK, checkout, execute

SKILL = ROOT / "skills/subrosa-migrate"
PROJECT = "github:BurntSushi/ripgrep"
# The commands of SKILL.md in an order that one checkout allows. The last one replaces `sr import`, so it has its own checkout.
STEPS = ("help <command>", "explain <code>", "--format json --version", "skill install", "--format json import --check",
         "build", "--format json test", "import", "export", "check", "fix", "clean", "--format json report <code>",
         "import --apply-fixes")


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
    main()
