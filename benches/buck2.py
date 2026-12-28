"""Build a crate with Buck2 and with Reindeer, which writes the build files of Buck2.

The project is the one of `buck2 init`, with the first example of Reindeer in it: a program that depends on the crate. The crate has its
default features, and each package has the version of the lock that Cargo and `sr` build. Reindeer writes no target for a test.

Reindeer stops at a package with a build script until a person writes a rule for it. The first result has no rule for a package. For the
second one, each package that Reindeer names has the rule that runs its script. A script that reads the metadata of another script needs
a longer rule."""
import json
import re
import shutil
import tomllib

TOOLS = ("buck2", "buck2WithBuildScripts")
PROGRAM = "root//project:test"
# The toolchains of `buck2 init` are for a demo. They name no path of a C compiler, and a build script needs one.
TOOLCHAINS = """load("@prelude//toolchains:cxx.bzl", "system_cxx_toolchain")
load("@prelude//toolchains:genrule.bzl", "system_genrule_toolchain")
load("@prelude//toolchains:python.bzl", "system_python_bootstrap_toolchain")
load("@prelude//toolchains:rust.bzl", "system_rust_toolchain")

system_cxx_toolchain(
    name = "cxx",
    archiver = "/usr/bin/ar",
    compiler = "/usr/bin/clang",
    cxx_compiler = "/usr/bin/clang++",
    linker = "/usr/bin/clang++",
    visibility = ["PUBLIC"],
)
system_genrule_toolchain(name = "genrule", visibility = ["PUBLIC"])
system_python_bootstrap_toolchain(name = "python_bootstrap", visibility = ["PUBLIC"])
system_rust_toolchain(name = "rust", default_edition = "2021", visibility = ["PUBLIC"])
"""
MANIFEST = """[package]
name = "third-party"
version = "0.0.0"
edition = "2021"

[workspace]

# Cargo wants a target, and nothing builds it.
[lib]
path = "none.rs"

[dependencies]
{name} = "={version}"
"""
# The global options give each package what Cargo gives it.
REINDEER = """vendor = false
unresolved_fixup_error = true
cargo_env = true
rustc_link_lib = true
rustc_link_search = true

[platform.linux-x86_64]
target = "x86_64-unknown-linux-gnu"
"""
# Cargo gives each script these variables, and Buck2 does not.
RULE = """[buildscript.run.env]
DEBUG = "true"
NUM_JOBS = "{jobs}"
PROFILE = "debug"
RUSTDOC = "rustdoc"
"""


def start(run, root, tools, depends=()):
    """Make a project with one program."""
    status, _, stderr = run([tools / "buck2", "init", root], root.parent)
    if status:
        raise OSError(f"buck2 init exited {status}. {stderr[-2048:]}")
    (root / "toolchains/BUCK").write_text(TOOLCHAINS, encoding="utf-8")
    (root / "project").mkdir()
    (root / "project/main.rs").write_text("fn main() {}\n", encoding="utf-8")
    (root / "project/BUCK").write_text(
        f'rust_binary(name = "test", srcs = ["main.rs"], deps = {json.dumps(depends)})\n', encoding="utf-8")


def judge(status, report):
    """The result of a build and its reason, or None without a verdict. Buck2 also ends with 0 when it builds nothing. A network and a
    checksum can fail too, so only a command of the build that fails is an error of the crate."""
    program = report["results"].get(PROGRAM, {"success": None, "configured": {}})
    if status == 0 and program["success"] == "SUCCESS":
        return ["works", None]
    errors = [error for one in program["configured"].values() for error in one["errors"]]
    if not errors or any(error["error_category"] != "USER" or not error["action_error"] for error in errors):
        return None
    action = errors[0]["action_error"]
    text = report["strings"][action["stderr_content"]]
    line = re.search("^error.*|panicked at .*\n.*", text, re.M)
    reason = " ".join(line[0].split()) if line else text[-200:].strip()
    return ["fails", f"{action['key']['owner'].split()[0].rpartition(':')[2]} · {reason}"]


def build(run, root, tools, jobs):
    """Build the program."""
    report = root.with_name(root.name + ".json")
    try:
        status, _, stderr = run([tools / "buck2", "build", "//project:test", "--build-report", report, "-j", str(jobs)], root)
    finally:
        # The server of Buck2 does not end with a command.
        run([tools / "buck2", "kill"], root, seconds=60)
    result = judge(status, json.loads(report.read_text(encoding="utf-8"))) if report.exists() else None
    if not result:
        raise OSError(f"buck2 build exited {status}. {stderr[-2048:]}")
    return result


def buckify(run, root, tools, lock):
    """Let Reindeer write the build files. Give the packages for which a person must write a rule first."""
    status, _, stderr = run([tools / "reindeer", "--third-party-dir", "third-party", "buckify"], root)
    asked = sorted(set(re.findall(r"(\S+) v\S+ has a build script, but", stderr)))
    if status and not asked:
        raise OSError(f"reindeer exited {status}. {stderr[-2048:]}")

    def packages(file):
        return {(package["name"], package["version"]) for package in tomllib.loads(file.read_text(encoding="utf-8"))["package"]}
    if other := packages(root / "third-party/Cargo.lock") - packages(lock) - {("third-party", "0.0.0")}:
        raise ValueError(f"Reindeer takes other versions than the lock: {sorted(other)}")
    return asked


def compare(run, project, lock, root, tools, jobs):
    """The result of a crate for each of `TOOLS`, with its reason. Without a rule to write, both have the same one."""
    results = []
    try:
        name, version = project.split()
        start(run, root, tools, [f"//third-party:{name}"])
        crates = root / "third-party"
        crates.mkdir()
        (crates / "Cargo.toml").write_text(MANIFEST.format(name=name, version=version), encoding="utf-8")
        (crates / "reindeer.toml").write_text(REINDEER, encoding="utf-8")
        shutil.copyfile(lock, crates / "Cargo.lock")
        asked = buckify(run, root, tools, lock)
        if asked:
            results.append(["needsRule", ", ".join(asked)])
        # A script that runs can depend on another package with a script, so Reindeer asks again. The same package twice is an error.
        while asked:
            for package in asked:
                (crates / "fixups" / package).mkdir(parents=True)
                (crates / "fixups" / package / "fixups.toml").write_text(RULE.format(jobs=jobs), encoding="utf-8")
            asked = buckify(run, root, tools, lock)
        results.append(build(run, root, tools, jobs))
    except (OSError, ValueError, KeyError) as error:
        results.append(["unavailable", str(error)])
    return dict(zip(TOOLS, results * 2))
