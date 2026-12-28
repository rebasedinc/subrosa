"""Compare what one pull request costs with `sr` and with the commands that most teams run in CI.

Each job starts from a new clone, as on GitHub. Its clock starts before it unpacks the cache of the last push to the main branch, and
ends after its last command. A download does not count. After a push, each tool keeps what its published action keeps. On the smaller
project, both sides must also find the same planted defects.
"""
import importlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

import benchmark as lab
import programs
from project_worker import CHANNEL, checkout, execute, source
from supply_chain import DATABASE

native = importlib.import_module("benchmark-host")

CARGO = ["cargo fmt --all --check", "cargo clippy --workspace --all-targets --locked", "cargo nextest run --workspace --locked",
         "cargo test --doc --workspace --locked", "cargo doc --workspace --no-deps --locked", "cargo deny --offline check"]
COMMANDS = {"sr": ["sr ci --locked", "sr doc --workspace --no-deps --locked"], "cargo": CARGO, "nextest": CARGO[2:3], "sccache": CARGO}
VERSIONS = {"sr": ["sr"], "cargo": ["cargo", "cargo-nextest", "cargo-deny", "rust-cache"], "nextest": ["cargo-nextest", "rust-cache"],
            "sccache": ["cargo", "cargo-nextest", "cargo-deny", "sccache"]}
# A file of each project, and the first line of the function that the pull request changes.
EDITS = {"ripgrep": ("crates/globset/src/lib.rs", "pub fn escape(s: &str) -> String {\n"),
         "tokio": ("tokio/src/io/read_buf.rs", "    pub fn capacity(&self) -> usize {\n")}
# Each process of nextest starts the tests of `ignore` in the same directory, so a team runs them one at a time.
NEXTEST = """[test-groups]
ignore = { max-threads = 1 }

[[profile.default.overrides]]
filter = "package(ignore)"
test-group = "ignore"
"""
LICENSES = """[licenses]
allow = ["MIT", "Apache-2.0", "BSD-3-Clause", "Unlicense", "Unicode-3.0"]
include-dev = true

[bans]
multiple-versions = "allow"
"""
PLANTED = """
/// ```
/// panic!();
/// ```
pub fn planted(x: u8)   -> bool {
    x == x
}

#[cfg(test)]
#[test]
fn planted_test() {
    panic!();
}
"""
# What both sides print for each defect.
DEFECTS = {"a layout": r"Diff in \S+\.rs:", "a lint": "#eq_op", "a failed test": r"test \S*planted_test \.\.\. FAILED",
           "a failed documentation test": r"planted \(line \d+\) \.\.\. FAILED",
           "a denied license": r"error\[(SR6020|rejected)\][^\n]*(\n[^\n]*)?unicode-ident"}
# The minutes stop a job that hangs. tokio needs 15 of them on four CPUs.
COMMITS, MINUTES = 20, 25
METRICS = {"time": (1e9, "s"), "cpu": (1e9, "s"), "disk": (2**20, "MiB"), "cache": (2**20, "MiB")}


class Machine(lab.Host):
    """The machine of the jobs. Each job has the same directory, because Cargo compiles a crate again in another one."""

    def prepare(self, temp, name):
        """Give each side the tree of a team that runs these checks, and the cache that holds only its downloads."""
        self.temp, self.root, self.trees, bin = temp, temp / "job", {}, temp / "bin"
        bin.mkdir()
        self.versions = {tool: programs.install(tool, bin) for tool in ("cargo-nextest", "cargo-deny", "sccache")} | {"rust-cache": "2.9.3"}
        (bin / "sr").symlink_to(os.environ["SR"])
        self.env |= {"PATH": f"{bin}{os.pathsep}{self.env['PATH']}", "CI": "true", "TMPDIR": str(self.root / "tmp"),
                     "SUBROSA_ADMISSION": str(temp / "a"), "SUBROSA_STORE": str(self.root / "store"),
                     "CARGO_HOME": str(self.root / "home"), "CARGO_INCREMENTAL": "0", "SCCACHE_CONF": os.devnull,
                     "SCCACHE_DIR": str(self.root / "sccache"), "SCCACHE_SERVER_UDS": str(temp / "sccache.sock")}
        commit, = re.findall(r'const REVISION: &str = "([a-f0-9]{40})";', (lab.ROOT / "src/source/advisory.rs").read_text())
        checkout("https://github.com/RustSec/advisory-db", commit, temp / "advisories" / DATABASE)
        plan, = json.loads(self.run([self.xtask, "lab", "run", name, "build", native.machine(), "--plan"]))["hosts"]
        project, = plan["projects"]
        self.project, self.file, self.line = name, *EDITS[name]
        self.repository, self.commit = project["url"].removeprefix("https://github.com/").removesuffix(".git"), project["revision"]
        (temp / "cargo").mkdir()
        tree = self.trees["cargo"] = source({}, f"github:{self.repository} {self.commit}", temp / "cargo")
        self.start()
        # The fuzz crates are a workspace of their own, which these commands of Cargo do not take.
        shutil.rmtree(tree / "fuzz", ignore_errors=True)
        (tree / "rust-toolchain.toml").write_text(f'[toolchain]\nchannel = "{CHANNEL}"\ncomponents = ["clippy", "rustfmt"]\n')
        (tree / "deny.toml").write_text(LICENSES)
        if name == "ripgrep":
            (tree / ".config").mkdir()
            (tree / ".config/nextest.toml").write_text(NEXTEST)
        for manifest in tree.rglob("Cargo.toml"):
            keys = tomllib.loads(manifest.read_text())
            with manifest.open("a") as stream:
                if manifest.parent == tree:
                    stream.write('\n[workspace.lints.clippy]\neq_op = "deny"\n')
                if "package" in keys and "lints" not in keys:
                    stream.write("\n[lints]\nworkspace = true\n")
        self.run(["cargo", "fmt", "--all"], tree)
        self.trees["sr"] = temp / "sr"
        shutil.copytree(tree, temp / "sr", symlinks=True)
        self.run(["sr", "import"], temp / "sr")
        manifest = temp / "sr/subrosa.toml"
        manifest.write_text(manifest.read_text().replace(
            "\n[policy]\n", '\n[policy]\nrequired = ["check", "test", "fmt", "supply-chain"]\n'))
        self.run(["sr", "fmt"], temp / "sr")
        for tree in self.trees.values():
            self.run(["git", "add", "--all"], tree)
            self.run(["git", "-c", "user.name=Lab", "-c", "user.email=lab@localhost", "commit", "-qm", "Add the checks"], tree)
        self.versions |= {tool: self.run([tool, "--version"], tree).split()[1] for tool in ("sr", "cargo")}
        self.downloads = {}
        for side, commands in {"sr": ["sr fetch --locked", "sr audit"], "cargo": ["cargo fetch --locked"]}.items():
            self.start(side)
            for command in commands:
                self.run(command.split(), self.root / "tree", seconds=300)
            self.downloads[side] = self.keep(side, "downloads")

    def start(self, side=None, change=None):
        """A new machine with the clone of a side."""
        if self.root.exists():
            lab.discard(self.root)
        (self.root / "home").mkdir(parents=True)
        (self.root / "tmp").mkdir()
        (self.root / "home/advisory-dbs").symlink_to(self.temp / "advisories")
        if side:
            self.run(["git", "clone", "-q", self.trees[side], self.root / "tree"])
        if change:
            change(self.root / "tree")

    def job(self, tool, cache, label, change=None, commands=None, status="ok"):
        """Run the commands of a tool. Give what they cost and what they print."""
        self.start("sr" if tool == "sr" else "cargo", change)
        script = [f"tar -C .. --use-compress-program 'zstd -d --long=30' -xf {cache}", "status=0",
                  *(f"echo '$ {command}'; time {command} || status=1" for command in commands or COMMANDS[tool]), "exit $status"]
        env = {"SUBROSA_OFFLINE": "true", "CARGO_NET_OFFLINE": "true"}
        if tool == "sccache":
            env["RUSTC_WRAPPER"] = "sccache"
            script[1:1], script[-1:-1] = ["sccache --start-server"], ["sccache --show-stats", "sccache --stop-server"]
        logs = self.out / self.project / tool / label
        logs.mkdir(parents=True, exist_ok=True)
        # The sampler can follow the disk space of a path. Only the end counts here, so it gets the empty path of the logs.
        self.run([self.xtask, "lab", "sample", logs, 1200, "on", logs, "--", self.root / "tree", "--", shutil.which("bash"), "-c", "\n".join(script)],
                 seconds=1200, extra=env)
        cost = lab.read(logs / "measurement.json")
        text = "".join((logs / f"0.{name}").read_text(errors="replace") for name in ("stdout", "stderr"))
        lab.require(cost["status"] == [status], f"{tool} is not {status} with {label}. {text[-3000:]}")
        places = [self.root / place for place in ("home", "store", "sccache", "tree/target")]
        return {"time": cost["wall_ns"], "cpu": cost["cpu_ns"], "disk": self.footprint([place for place in places if place.exists()])}, text

    def keep(self, tool, label):
        """Pack what the action of a tool saves after a push. rust-cache 2.9.3 drops each crate of the project, each file outside three
        directories of a profile, and the unpacked packages without a native library."""
        tree, target = self.root / "tree", self.root / "tree/target"
        kept = {"sr": ["store"], "sccache": ["home/registry", "sccache"]}.get(tool, ["home/registry", "tree/target"])
        for place in kept:
            (self.root / place).mkdir(parents=True, exist_ok=True)
        if tool == "sr":
            self.run(["sr", "store", "gc", "--ci"], tree)
        else:
            self.run(["cargo", "clean", "--workspace", "--locked", "--offline"], tree)
            unpacked = [path for path in self.root.glob("home/registry/src/*/*") if not re.search(r"-sys-\d", path.name)]
            for path in (*unpacked, *target.glob("*"), *target.glob("debug/*")):
                if path.name not in ("debug", "build", ".fingerprint", "deps", "CACHEDIR.TAG"):
                    shutil.rmtree(path) if path.is_dir() else path.unlink()
        archive = self.temp / f"{tool}-{label}.tar.zst"
        # The form of `actions/cache`. The default form of tar drops the fractions of a second of a time, so each tool builds again.
        self.run(["tar", "--posix", "-C", self.root, "--use-compress-program", "zstd -T0 --long=30", "-cf", archive, *kept], seconds=300)
        return archive

    def edit(self, number):
        """The change of one function."""
        def change(tree):
            text = (tree / self.file).read_text()
            lab.require(text.count(self.line) == 1, f"{self.file} has no such function")
            indent = self.line[:-len(self.line.lstrip())]
            (tree / self.file).write_text(text.replace(self.line, f"{self.line}{indent}    std::hint::black_box({number});\n"))
        return change

    def plant(self, tree):
        with (tree / self.file).open("a") as stream:
            stream.write(PLANTED)

    def deny(self, tree):
        for path in (tree / "deny.toml", tree / "subrosa.toml"):
            if path.exists():
                path.write_text(re.sub(r', \\?"Unicode-3.0\\?"', "", path.read_text()))


def passed(text):
    """The tests that passed, from the summary of `sr`, of nextest and of each documentation test."""
    return sum(map(int, re.findall(r"(\d+) (?:tests )?passed", text)))


def main(name):
    if name not in EDITS or "SR" not in os.environ:
        sys.exit(f"Select {' or '.join(EDITS)}, and give the candidate with --sr PATH")
    out = lab.ROOT / "benchmark_results" / f"pull-request-{name}"
    out.mkdir(parents=True)
    host, samples, tests = Machine(os.environ["XTASK"], out, MINUTES), defaultdict(dict), {}
    date = datetime.now(timezone.utc).isoformat(timespec="seconds")
    with native.exclusive(), tempfile.TemporaryDirectory(prefix="sr-", dir="/var/tmp", ignore_cleanup_errors=True) as temp:
        host.prepare(Path(temp), name)
        # On four CPUs, tokio with all the tools takes more than 20 minutes.
        tools, caches = [tool for tool in COMMANDS if (name, tool) != ("tokio", "sccache")], {}

        def add(workflow, tool, costs):
            for metric, value in costs.items():
                samples[workflow, metric][tool] = [value]

        # One run is enough. Two runs on one machine differed by at most 4%.
        for tool in tools:
            costs, text = host.job(tool, host.downloads["sr" if tool == "sr" else "cargo"], "empty")
            tests[tool] = passed(text)
            caches[tool] = host.keep(tool, "main")
            add("empty cache", tool, costs | {"cache": caches[tool].stat().st_size})
            add("one changed function", tool, host.job(tool, caches[tool], "changed", host.edit(0))[0])
            add("no change", tool, host.job(tool, caches[tool], "unchanged")[0])
        # The tests of trybuild that the import replaces have no name of their own in `sr`.
        replaced = sum(path.read_text().count("\nreplaces = ") for path in host.trees["sr"].rglob("subrosa.toml"))
        lab.require(tests["sr"] + replaced >= tests["cargo"], f"sr runs {tests['sr']} tests and Cargo {tests['cargo']}")
        if name == "ripgrep":
            for tool in ("sr", "cargo"):
                # `sr ci` checks the licenses before it builds, so a denied license is in a pull request of its own.
                text = host.job(tool, caches[tool], "defects", host.plant, status="failed")[1]
                text += host.job(tool, caches[tool], "license", host.deny, COMMANDS[tool][:1] if tool == "sr" else CARGO[-1:], "failed")[1]
                missed = [defect for defect, pattern in DEFECTS.items() if not re.search(pattern, text)]
                lab.require(not missed, f"{tool} does not report {', '.join(missed)}")
            # rust-cache saves no second time before `Cargo.lock` changes. The action of Subrosa saves after each push.
            for number in range(COMMITS):
                host.job("sr", caches["sr"], "commits", host.edit(number + 1))
                caches["sr"] = host.keep("sr", "main")
            for tool in ("sr", "cargo", "nextest"):
                add("twenty commits", tool, host.job(tool, caches[tool], "commits", host.edit(COMMITS + 1))[0] | {"cache": caches[tool].stat().st_size})
    lab.save(out / "pullRequest.json", {
        "revision": execute(["git", "rev-parse", "HEAD"]), "date": date, "machine": f"pull-request-{name}",
        "host": json.loads(host.run([host.xtask, "lab", "machine"])), "revisions": {name: {"repository": host.repository, "commit": host.commit}},
        "tools": {tool: {"versions": {key: host.versions[key] for key in VERSIONS[tool]}, "commands": COMMANDS[tool]} for tool in tools},
        "tests": {name: {tool: tests[tool] for tool in ("sr", "cargo")}}, "defects": {name: list(DEFECTS)} if name == "ripgrep" else {},
        "rows": [{"project": name, "workflow": workflow, "metric": metric} | {tool: row.get(tool) for tool in COMMANDS}
                 for (workflow, metric), row in samples.items()]})
    for (workflow, metric), row in samples.items():
        scale, unit = METRICS[metric]
        print(f"{workflow}, {metric}: " + ", ".join(f"{tool} {value / scale:,.1f} {unit}" for tool, [value] in row.items()))


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
