//! The commands of `sr` and their options.

use super::{Arg, Command, Group, Opt};

/// `--help`, `-h`.
pub(crate) const HELP: Opt = Opt {
    long: "help",
    short: Some('h'),
    value: None,
    values: &[],
    repeatable: false,
    summary: "Show help",
};

/// `--version`, `-V`.
pub(crate) const VERSION: Opt = Opt {
    long: "version",
    short: Some('V'),
    value: None,
    values: &[],
    repeatable: false,
    summary: "Show version",
};

/// `--format <format>`.
pub(crate) const FORMAT: Opt = Opt {
    long: "format",
    short: None,
    value: Some("format"),
    values: &["human", "json"],
    repeatable: false,
    summary: "human or json",
};

/// `--color <when>`.
pub(crate) const COLOR: Opt = Opt {
    long: "color",
    short: None,
    value: Some("when"),
    values: &["auto", "always", "never"],
    repeatable: false,
    summary: "auto, always, or never",
};

/// `--unstable <gate>`, `-Z`.
pub(crate) const UNSTABLE: Opt = Opt {
    long: "unstable",
    short: Some('Z'),
    value: Some("gate"),
    values: &[],
    repeatable: true,
    summary: "Enable an unstable feature (subrosa has none)",
};

/// `--set <key=value>`.
pub(crate) const SET: Opt = Opt {
    long: "set",
    short: None,
    value: Some("key=value"),
    values: &[],
    repeatable: true,
    summary: "Override a key of the machine or of the root manifest for this run",
};

/// `--offline`: the machine key `offline` for this run.
pub(crate) const OFFLINE: Opt = Opt {
    long: "offline",
    short: None,
    value: None,
    values: &[],
    repeatable: false,
    summary: "Use no network, and name what the store lacks",
};

/// `--jobs <n>`, `-j`: the machine key `jobs` for this run.
pub(crate) const JOBS: Opt = Opt {
    long: "jobs",
    short: Some('j'),
    value: Some("n"),
    values: &[],
    repeatable: false,
    summary: "Run at most this many actions and tool threads at once (the machine key `jobs`)",
};

/// `--trace <file>`.
pub(crate) const TRACE: Opt = Opt {
    long: "trace",
    short: None,
    value: Some("file"),
    values: &[],
    repeatable: false,
    summary: "Write a Chrome trace of the command to this file",
};

/// The detail of each command that runs as a trial (overview §3.3, "Trial").
const TRIAL: &str = "In a Cargo checkout with no `subrosa.toml`, the command is a trial. It reads the Cargo files as \
                     `sr import` does. It writes its outputs below its own output directory. Build scripts and tests can write other files. With `--locked`, `Cargo.lock` \
                     must exist and must not change, as with Cargo.";

/// `--allow-dirty`.
const ALLOW_DIRTY: Opt = Opt {
    long: "allow-dirty",
    short: None,
    value: None,
    values: &[],
    repeatable: false,
    summary: "Let an archive take a file that differs from the commit, and print each one",
};

/// `--explain`.
const EXPLAIN: Opt = Opt {
    long: "explain",
    short: None,
    value: None,
    values: &[],
    repeatable: false,
    summary: "Show what was recomputed and read, and why",
};

/// The package, the table, and the condition of the entry of `sr add` and `sr remove`.
const ENTRY: [Opt; 5] = [
    Opt {
        long: "tool",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Select the root [tools] entry and its independent lock solution",
    },
    Opt {
        long: "package",
        short: Some('p'),
        value: Some("name"),
        values: &[],
        repeatable: false,
        summary: "The package to edit (the member of this directory when none)",
    },
    Opt {
        long: "test",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Edit `[test-deps]`, not `[deps]`",
    },
    Opt {
        long: "build",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Edit `[build-deps]`, not `[deps]`",
    },
    Opt {
        long: "when",
        short: None,
        value: Some("condition"),
        values: &[],
        repeatable: false,
        summary: "Edit the entry of this `cfg(…)` condition (the entry of each target when none)",
    },
];

/// The options of `sr add`.
const ADD: [Opt; 15] = [
    ENTRY[0],
    ENTRY[1],
    ENTRY[2],
    ENTRY[3],
    ENTRY[4],
    RUN[10],
    Opt {
        long: "features",
        short: Some('F'),
        value: Some("list"),
        values: &[],
        repeatable: true,
        summary: "Enable these features of the dependency, separated by commas",
    },
    Opt {
        long: "no-default-features",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Disable the default features of the dependency",
    },
    Opt {
        long: "optional",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Make the dependency optional, for a `dep:` feature",
    },
    Opt {
        long: "registry",
        short: None,
        value: Some("name"),
        values: &[],
        repeatable: false,
        summary: "The registry of the dependency (crates-io when none)",
    },
    Opt {
        long: "path",
        short: None,
        value: Some("dir"),
        values: &[],
        repeatable: false,
        summary: "The directory of the dependency, relative to the manifest",
    },
    Opt {
        long: "git",
        short: None,
        value: Some("url"),
        values: &[],
        repeatable: false,
        summary: "The git repository of the dependency, with `--rev`, `--tag`, or `--branch`",
    },
    Opt {
        long: "rev",
        short: None,
        value: Some("commit"),
        values: &[],
        repeatable: false,
        summary: "The commit of `--git`",
    },
    Opt {
        long: "tag",
        short: None,
        value: Some("tag"),
        values: &[],
        repeatable: false,
        summary: "The tag of `--git`",
    },
    Opt {
        long: "branch",
        short: None,
        value: Some("branch"),
        values: &[],
        repeatable: false,
        summary: "The branch of `--git`",
    },
];

/// The package options of `sr new` and `sr init`.
const CREATE: [Opt; 2] = [
    Opt {
        long: "lib",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Create a library, not a binary",
    },
    Opt {
        long: "name",
        short: None,
        value: Some("name"),
        values: &[],
        repeatable: false,
        summary: "The package name (the directory name when none)",
    },
];

/// The argument of `sr editor project` and `sr editor check`.
const EDITOR: [Arg; 1] = [Arg {
    name: "path",
    summary: "A file or directory of the project, or the argument of rust-analyzer (the current directory when none)",
    required: false,
    values: &[],
    rest: false,
    many: false,
}];

/// The kinds of root crates of a plan (`--kind`).
pub(crate) const KINDS: &[&str] = &["lib", "bin", "test", "bench", "example", "cdylib", "staticlib", "fuzz"];

/// The option of `sr test` that writes a bundle, which a run with no runner for its target gives too.
pub(in crate::cli) const BUNDLE: Opt = Opt {
    long: "bundle",
    short: None,
    value: Some("file"),
    values: &[],
    repeatable: false,
    summary: "Build the tests, then write their plan and each file that they need to this file, and run nothing",
};

/// `--locked`.
pub(in crate::cli) const LOCKED: Opt = Opt {
    long: "locked",
    short: None,
    value: None,
    values: &[],
    repeatable: false,
    summary: "Fail when a lock needs a change",
};

const RUST_PLAN: Opt = Opt {
    summary: "Show the release and check availability without installing or changing the selection",
    ..CI[1]
};
const TOOL_PACKAGE: Arg = Arg {
    name: "package",
    summary: "The package that provides the executable",
    required: true,
    values: &[],
    rest: false,
    many: false,
};
const TOOL_PLAN: Opt = Opt {
    summary: "Show the selection and effects without building or publishing tools",
    ..CI[1]
};
const CHANNEL: Arg = Arg {
    name: "channel",
    summary: "A release, stable, beta, nightly or nightly-YYYY-MM-DD",
    required: true,
    values: &[],
    rest: false,
    many: false,
};
const INSTALLATION: Arg = Arg {
    name: "id",
    summary: "The managed installation ID from `sr toolchain list`",
    ..CHANNEL
};
const COMPONENT: Opt = Opt {
    long: "component",
    short: None,
    value: Some("name"),
    values: &[],
    repeatable: true,
    summary: "Include this Rust component",
};
const RUST_TARGET: Opt = Opt {
    long: "target",
    short: None,
    value: Some("triple"),
    values: &[],
    repeatable: true,
    summary: "Include the Rust standard library for this target",
};

/// The options of `sr ci`.
const CI: [Opt; 10] = [
    LOCKED,
    Opt {
        long: "plan",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Print the items of the required checks and their shards, and run nothing",
    },
    Opt {
        long: "shards",
        short: None,
        value: Some("count"),
        values: &[],
        repeatable: false,
        summary: "Give the plan at most this many shards (1 by default)",
    },
    Opt {
        long: "weights",
        short: None,
        value: Some("record"),
        values: &[],
        repeatable: true,
        summary: "Weigh each item of the plan by its work in this shard record of an earlier run",
    },
    Opt {
        long: "partition",
        short: None,
        value: Some("k/n"),
        values: &[],
        repeatable: false,
        summary: "Run shard k of n of the plan of `--plan-file`. A shard past the plan is empty",
    },
    Opt {
        long: "plan-file",
        short: None,
        value: Some("file"),
        values: &[],
        repeatable: false,
        summary: "The JSON output of `sr ci --plan` that `--partition` runs",
    },
    Opt {
        long: "record",
        short: None,
        value: Some("file"),
        values: &[],
        repeatable: false,
        summary: "Also write the shard record of `--partition` to this file",
    },
    UNSET_ENV,
    VERIFY_REUSE,
    SINCE,
];

const UNSET_ENV: Opt = Opt {
    long: "unset-env",
    short: None,
    value: Some("name"),
    values: &[],
    repeatable: true,
    summary: "Remove an inherited test variable before the project and runner set theirs. Repeat or use `[test] unset-env`",
};

/// Test execution for a required check that verifies each recorded pass.
const VERIFY_REUSE: Opt = Opt {
    long: "verify-reuse",
    short: None,
    value: None,
    values: &[],
    repeatable: false,
    summary: "Run each test whose recorded pass would stand for its run, and compare the two outcomes",
};

/// `--verify-reuse` of a build, which `sr test --no-run` is too.
const VERIFY_BUILD: Opt = Opt {
    summary: "Run each reused compile and build script again, and compare the result with the saved one",
    ..VERIFY_REUSE
};

/// `--sanitize`: the sanitizer of each unit of the target, with the toolchain of the `nightly` role.
const SANITIZE: Opt = Opt {
    long: "sanitize",
    short: None,
    value: Some("kind"),
    values: SANITIZERS,
    repeatable: false,
    summary: "Build each unit of the target with this sanitizer, on the nightly toolchain",
};

/// The sanitizers of `--sanitize`, in the order of `toolchain::Sanitizer::ALL`.
pub(crate) const SANITIZERS: &[&str] = &["address", "leak"];

/// `--since`: the work that the changes since a base commit can affect.
const SINCE: Opt = Opt {
    long: "since",
    short: None,
    value: Some("revision"),
    values: &[],
    repeatable: false,
    summary: "Run only the work that the changes since this revision can affect (`<revision>...` for the merge base)",
};

/// `--lock`: the lock of the document of `sr query inventory`.
const LOCK: Opt = Opt {
    long: "lock",
    short: None,
    value: Some("file"),
    values: &[],
    repeatable: false,
    summary: "Print the packages of this lock alone, such as subrosa.lock",
};

/// `--registry`: the registry of `sr package` and `sr publish`.
const REGISTRY: Opt = Opt {
    long: "registry",
    short: None,
    value: Some("name"),
    values: &[],
    repeatable: false,
    summary: "The registry to use when `publish` names more than one",
};

/// `--token`: the token of a registry for `sr publish` and `sr yank`.
const TOKEN: Opt = Opt {
    long: "token",
    short: None,
    value: Some("token"),
    values: &[],
    repeatable: false,
    summary: "Use this registry token, not its variable or credential provider",
};

/// `--workspace` selects every member, including those outside the project's defaults.
const WORKSPACE: Opt = Opt {
    long: "workspace",
    short: None,
    value: None,
    values: &[],
    repeatable: false,
    summary: "Select each member, and ignore `--package`",
};

/// The options of a plan request, `--plan` and `--explain` for the commands that print plans, and
/// `--since`.
const PLAN: [Opt; 16] = [
    Opt {
        long: "package",
        short: Some('p'),
        value: Some("name"),
        values: &[],
        repeatable: true,
        summary: "Select this package (when none: the member of this directory, else the default members)",
    },
    WORKSPACE,
    Opt {
        long: "kind",
        short: None,
        value: Some("kind"),
        values: KINDS,
        repeatable: true,
        summary: "Select this kind of root crate (lib and bin when none). `sr build` builds lib in each of its kinds",
    },
    Opt {
        long: "target",
        short: None,
        value: Some("target"),
        values: &[],
        repeatable: false,
        summary: "The target (the host when none)",
    },
    Opt {
        long: "profile",
        short: None,
        value: Some("name"),
        values: &[],
        repeatable: false,
        summary: "The profile (dev when none)",
    },
    Opt {
        long: "release",
        short: Some('r'),
        value: None,
        values: &[],
        repeatable: false,
        summary: "Use the release profile, as `--profile release`",
    },
    Opt {
        long: "features",
        short: Some('F'),
        value: Some("list"),
        values: &[],
        repeatable: true,
        summary: "Enable these features of the root packages, separated by commas",
    },
    Opt {
        long: "all-features",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Enable each feature of the root packages",
    },
    Opt {
        long: "no-default-features",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Disable the default features of the root packages",
    },
    Opt {
        long: "isolated",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Give third-party packages only the features that this request enables",
    },
    Opt {
        long: "plan",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Print the plan and run nothing",
    },
    Opt {
        summary: "With `--plan`, show the cause of each feature, and the needs, key, and environment of each action",
        ..EXPLAIN
    },
    Opt {
        long: "fail-fast",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Start no action after the first failure",
    },
    LOCKED,
    SINCE,
    SANITIZE,
];

/// The options of `sr build`: those of a plan request, `--deps`, and `--verify-reuse`.
const BUILD: [Opt; 19] = [
    PLAN[0],
    PLAN[1],
    PLAN[2],
    PLAN[3],
    PLAN[4],
    PLAN[5],
    PLAN[6],
    PLAN[7],
    PLAN[8],
    PLAN[9],
    PLAN[10],
    PLAN[11],
    PLAN[12],
    PLAN[13],
    PLAN[14],
    PLAN[15],
    Opt {
        long: "deps",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Build only the third-party units, from the manifests and the lock",
    },
    Opt {
        long: "message-format",
        short: None,
        value: Some("format"),
        values: &["json"],
        repeatable: false,
        summary: "Emit Cargo compiler messages for external tools",
    },
    VERIFY_BUILD,
];

/// The options of `sr doc`: those of a plan request but `--kind` and `--since`, `--no-deps`,
/// `--document-private-items`, and `--open`.
const DOC: [Opt; 16] = [
    PLAN[0],
    PLAN[1],
    PLAN[3],
    PLAN[4],
    PLAN[5],
    PLAN[6],
    PLAN[7],
    PLAN[8],
    PLAN[9],
    PLAN[10],
    PLAN[11],
    PLAN[12],
    PLAN[13],
    Opt {
        long: "no-deps",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Document the root crates only, not the libraries that they link",
    },
    Opt {
        long: "document-private-items",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Document the private items of each root crate",
    },
    Opt {
        long: "open",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Open the page of the first root crate after a success",
    },
];

/// The options of `sr check`: those of a plan request, `--all-contexts`, `--msrv`, those of a candidate, and
/// `--verify-reuse`.
const CHECK: [Opt; 21] = [
    PLAN[0],
    PLAN[1],
    PLAN[2],
    PLAN[3],
    PLAN[4],
    PLAN[5],
    PLAN[6],
    PLAN[7],
    PLAN[8],
    PLAN[9],
    PLAN[10],
    PLAN[11],
    PLAN[12],
    PLAN[13],
    PLAN[14],
    SANITIZE,
    Opt {
        long: "all-contexts",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Check each feature context that the feature policy of a root package declares",
    },
    Opt {
        long: "msrv",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Check each feature context of each root package that states `rust-version`, with that exact rustc",
    },
    CANDIDATE[0],
    CANDIDATE[1],
    VERIFY_BUILD,
];

/// `--edits` and `--accept` of `sr check` and `sr test`.
const CANDIDATE: [Opt; 2] = [
    Opt {
        long: "edits",
        short: None,
        value: Some("file"),
        values: &[],
        repeatable: false,
        summary: "Check a candidate: the project with the edit set of this JSON Lines file (`-` for standard input)",
    },
    Opt {
        long: "accept",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Write the edit set into the project when the candidate passes",
    },
];

/// `--package` of a command that checks the whole project when it names no package.
const PACKAGE_OF_PROJECT: Opt = Opt {
    summary: "Select this package (each member when none)",
    ..PLAN[0]
};

/// The invariants read the policy contexts of the selected packages, which select their own features and crate kinds.
const INVARIANTS: [Opt; 5] = [PACKAGE_OF_PROJECT, WORKSPACE, PLAN[3], PLAN[4], PLAN[5]];

/// The options that select a context: the name of the package, the target, a list of features, each feature, and no
/// default feature.
pub(in crate::cli) const CONTEXT: [Opt; 5] = [PLAN[0], PLAN[3], PLAN[6], PLAN[7], PLAN[8]];

/// `sr fix` takes the options of the required check, and `--baseline`.
const FIX: [Opt; 6] = [
    PACKAGE_OF_PROJECT,
    WORKSPACE,
    PLAN[3],
    PLAN[4],
    PLAN[5],
    Opt {
        long: "baseline",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Allow each unused dependency in the root manifest, and write no other fix",
    },
];

/// Evidence reads the same unit contexts as a build. It has no execution options.
const EVIDENCE: [Opt; 12] = [
    PACKAGE_OF_PROJECT,
    WORKSPACE,
    PLAN[2],
    PLAN[3],
    PLAN[4],
    PLAN[5],
    PLAN[6],
    PLAN[7],
    PLAN[8],
    PLAN[9],
    Opt {
        long: "mode",
        short: None,
        value: Some("mode"),
        values: &["check", "build"],
        repeatable: false,
        summary: "The producer mode (check when none)",
    },
    Opt {
        long: "fact",
        short: None,
        value: Some("kind"),
        values: crate::evidence::KINDS,
        repeatable: true,
        summary: "A requested fact kind (native-output facts when none)",
    },
];

/// The options of `sr test`: those of a build request but `--kind`, `--plan`, and `--explain`, those of
/// a candidate, and those of the plans and the shards of `sr ci` for the obligation `test`.
/// The profile is `test` when none.
const TEST: &[Opt] = &[
    PLAN[0],
    PLAN[1],
    PLAN[3],
    Opt {
        summary: "The profile (test when none)",
        ..PLAN[4]
    },
    PLAN[5],
    PLAN[6],
    PLAN[7],
    PLAN[8],
    PLAN[9],
    PLAN[12],
    LOCKED,
    Opt {
        long: "no-capture",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Give each libtest harness `--nocapture`, and print the output of each run, also when it passed",
    },
    Opt {
        long: "no-run",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Build each selected test binary, and run no test",
    },
    SINCE,
    Opt {
        long: "junit",
        short: None,
        value: Some("file"),
        values: &[],
        repeatable: false,
        summary: "Write a JUnit report of each run to this file, also when a run failed",
    },
    Opt {
        long: "failed",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Run only the tests that failed last time or have no recorded outcome",
    },
    Opt {
        long: "seed",
        short: None,
        value: Some("seed"),
        values: &[],
        repeatable: false,
        summary: "Seed the entropy of each test with this value of 1 to 16 hex digits",
    },
    Opt {
        long: "fixture",
        short: None,
        value: Some("name=package/bin"),
        values: &[],
        repeatable: true,
        summary: "Build a binary with default features and give tests its path in this variable",
    },
    UNSET_ENV,
    Opt {
        summary: "Run each test whose recorded pass would stand for its run, and compare the two outcomes. With \
                  `--no-run`, run each reused compile again instead",
        ..VERIFY_REUSE
    },
    CANDIDATE[0],
    CANDIDATE[1],
    Opt {
        long: "bless",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Write each expected file of a compile-fail case that is missing or differs, and pass its case",
    },
    Opt {
        summary: "Print the items of the tests and their shards, and run nothing",
        ..CI[1]
    },
    CI[2],
    CI[3],
    CI[4],
    Opt {
        summary: "The JSON output of `sr test --plan` that `--partition` runs",
        ..CI[5]
    },
    CI[6],
    Opt {
        long: "coverage",
        short: None,
        value: Some("format"),
        values: COVERAGE,
        repeatable: true,
        summary: "Run the tests with the coverage profile, then write this coverage report below target/",
    },
    SANITIZE,
    BUNDLE,
    Opt {
        long: "run-bundle",
        short: None,
        value: Some("file"),
        values: &[],
        repeatable: false,
        summary: "Run the tests of this bundle with no compile: the shard of `--partition`, else each test",
    },
];

/// The reports of `sr test --coverage`, in the order of `exec::Coverage::ALL`.
pub(crate) const COVERAGE: &[&str] = &["lcov", "json", "html"];

/// The options of `sr bench`: those of `sr test`, with the profile `bench` when none.
const BENCH: [Opt; 12] = [
    TEST[0],
    TEST[1],
    TEST[2],
    Opt {
        summary: "The profile (bench when none)",
        ..TEST[3]
    },
    TEST[4],
    TEST[5],
    TEST[6],
    TEST[7],
    TEST[8],
    TEST[9],
    TEST[10],
    SANITIZE,
];

/// The options of `sr fuzz`: those of a request of `sr test` but `--workspace`, `--release`, and
/// `--isolated`, with the profile `fuzz` and the sanitizer `address` when none, the budget and the seed of each
/// campaign, the file of one input (One input), `--minimize` (Minimization), and `--no-capture`.
const FUZZ: [Opt; 15] = [
    PLAN[0],
    PLAN[3],
    Opt {
        summary: "The profile (fuzz when none)",
        ..PLAN[4]
    },
    PLAN[6],
    PLAN[7],
    PLAN[8],
    PLAN[12],
    LOCKED,
    Opt {
        summary: "The sanitizer of each unit of the target (address when none)",
        ..SANITIZE
    },
    Opt {
        long: "runs",
        short: None,
        value: Some("count"),
        values: &[],
        repeatable: false,
        summary: "Run each campaign for this many inputs, from an empty scratch corpus, with the seed 1 when none",
    },
    Opt {
        long: "seconds",
        short: None,
        value: Some("count"),
        values: &[],
        repeatable: false,
        summary: "Run each campaign for this many seconds, from the scratch corpus of the last one",
    },
    Opt {
        long: "seed",
        short: None,
        value: Some("seed"),
        values: &[],
        repeatable: false,
        summary: "The seed of libFuzzer for each campaign",
    },
    Opt {
        long: "input",
        short: None,
        value: Some("file"),
        values: &[],
        repeatable: false,
        summary: "Run the fuzz crate once on this file, in place of a campaign, and print its output",
    },
    Opt {
        long: "minimize",
        short: None,
        value: None,
        values: &[],
        repeatable: false,
        summary: "Write the smallest corpus of equal coverage into the corpus of each fuzz crate, in place of a campaign",
    },
    Opt {
        summary: "Print the kept output of each campaign, also when it passed: the head and the tail of each stream",
        ..TEST[11]
    },
];

/// The options of `sr run`: those of a build request but `--workspace`, `--kind`, `--plan`, and
/// `--explain`, and the crate to run.
const RUN: [Opt; 13] = [
    PLAN[0],
    PLAN[3],
    PLAN[4],
    PLAN[5],
    PLAN[6],
    PLAN[7],
    PLAN[8],
    PLAN[9],
    PLAN[12],
    LOCKED,
    Opt {
        long: "bin",
        short: None,
        value: Some("name"),
        values: &[],
        repeatable: false,
        summary: "The binary to run",
    },
    Opt {
        long: "example",
        short: None,
        value: Some("name"),
        values: &[],
        repeatable: false,
        summary: "The example to run",
    },
    SANITIZE,
];

/// An option of a Cargo command line that `sr cargo` answers.
const fn cargo_opt(long: &'static str, short: Option<char>, value: Option<&'static str>, summary: &'static str) -> Opt {
    Opt {
        long,
        short,
        value,
        values: &[],
        repeatable: false,
        summary,
    }
}

const CARGO_MANIFEST: Opt = cargo_opt(
    "manifest-path",
    None,
    Some("path"),
    "The `Cargo.toml` of the project to answer for",
);
const CARGO_LOCKED: Opt = cargo_opt("locked", None, None, "Fail when a lock needs a change");
const CARGO_FROZEN: Opt = cargo_opt("frozen", None, None, "`--locked` and `--offline`");
const CARGO_QUIET: Opt = cargo_opt("quiet", Some('q'), None, "Accepted, with no effect");
const CARGO_VERBOSE: Opt = cargo_opt("verbose", Some('v'), None, "Accepted, with no effect");

/// The options of `sr cargo build` and `sr cargo rustc` that Cargo has and `sr build` does not.
const CARGO_BUILD: [Opt; 10] = [
    Opt {
        values: &[
            "json",
            "json-render-diagnostics",
            "json-diagnostic-rendered-ansi",
            "json-diagnostic-short",
        ],
        ..cargo_opt(
            "message-format",
            None,
            Some("format"),
            "Print the build messages of Cargo in a JSON form",
        )
    },
    CARGO_MANIFEST,
    cargo_opt("lib", None, None, "Build the library"),
    cargo_opt("bins", None, None, "Build each binary"),
    cargo_opt("examples", None, None, "Build each example"),
    Opt {
        repeatable: true,
        ..cargo_opt("bin", None, Some("name"), "Build this binary")
    },
    Opt {
        repeatable: true,
        ..cargo_opt("example", None, Some("name"), "Build this example")
    },
    CARGO_FROZEN,
    CARGO_QUIET,
    CARGO_VERBOSE,
];

/// `sr cargo`: the Cargo command lines that subrosa answers (`cli/cargo.rs` and `view/cargo.rs`).
const CARGO: Command = Command {
    name: "cargo",
    summary: "Answer a Cargo command for a tool that runs Cargo",
    detail: "The words after `cargo` are a Cargo command line. A tool that runs `$CARGO` gets the same answers when \
             `CARGO` names `sr`. subrosa refuses each command and each option of Cargo that it does not answer.",
    group: Group::Inspect,
    hidden: false,
    options: &[],
    args: &[],
    subcommands: &[
        Command {
            name: "metadata",
            summary: "Print the project as Cargo metadata of format version 1",
            detail: "",
            group: Group::Inspect,
            hidden: false,
            options: &[
                Opt {
                    values: &["1"],
                    ..cargo_opt("format-version", None, Some("version"), "The format of the output: 1")
                },
                cargo_opt("no-deps", None, None, "Leave out the dependencies"),
                Opt {
                    repeatable: true,
                    ..cargo_opt("features", Some('F'), Some("features"), "Select these features")
                },
                cargo_opt("all-features", None, None, "Select each feature"),
                cargo_opt("no-default-features", None, None, "Leave out the default features"),
                CARGO_MANIFEST,
                CARGO_LOCKED,
                CARGO_FROZEN,
                CARGO_QUIET,
                CARGO_VERBOSE,
            ],
            args: &[],
            subcommands: &[],
        },
        Command {
            name: "locate-project",
            summary: "Print the path of the `Cargo.toml` of the project",
            detail: "",
            group: Group::Inspect,
            hidden: false,
            options: &[
                cargo_opt("workspace", None, None, "Name the manifest of the workspace root"),
                Opt {
                    values: &["json", "plain"],
                    ..cargo_opt(
                        "message-format",
                        None,
                        Some("format"),
                        "The form of the output: json or plain",
                    )
                },
                CARGO_MANIFEST,
                CARGO_LOCKED,
                CARGO_FROZEN,
                CARGO_QUIET,
                CARGO_VERBOSE,
            ],
            args: &[],
            subcommands: &[],
        },
        Command {
            name: "version",
            summary: "Print the Cargo version of the selected toolchain",
            detail: "`sr cargo --version` and `sr cargo -V` print the same line.",
            group: Group::Inspect,
            hidden: false,
            options: &[],
            args: &[],
            subcommands: &[],
        },
        Command {
            name: "build",
            summary: "Build as `sr build`, with the JSON messages of Cargo",
            detail: "With a JSON message format, the command prints the messages of `cargo build`. Each other option is \
                     an option of `sr build`.",
            group: Group::Inspect,
            hidden: false,
            options: &CARGO_BUILD,
            args: &[],
            subcommands: &[],
        },
        Command {
            name: "rustc",
            summary: "Build as `sr cargo build`, for tools that run `cargo rustc`",
            detail: "The command takes no argument for rustc after `--`.",
            group: Group::Inspect,
            hidden: false,
            options: &CARGO_BUILD,
            args: &[],
            subcommands: &[],
        },
    ],
};

/// The most bytes of the summary of a command. A command list then fits 80 columns, beside the longest name.
pub(super) const SUMMARY: usize = 60;

/// Whether the summary of each command of `commands`, and of each command below it, has at most [`SUMMARY`] bytes.
const fn brief(commands: &[Command]) -> bool {
    let mut at = 0;
    while at < commands.len() {
        if commands[at].summary.len() > SUMMARY || !brief(commands[at].subcommands) {
            return false;
        }
        at += 1;
    }
    true
}

const _: () = assert!(
    brief(COMMANDS),
    "shorten the summary of a command, and put the rest in its detail"
);

/// Each top-level command.
pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "init",
        summary: "Create a package in an existing directory",
        detail: "Existing source files stay.",
        group: Group::Project,
        hidden: false,
        options: &CREATE,
        args: &[Arg {
            name: "path",
            summary: "The package directory (the current directory when none)",
            required: false,
            values: &[],
            rest: false,
            many: false,
        }],
        subcommands: &[],
    },
    Command {
        name: "new",
        summary: "Create a package in a new directory",
        detail: "The package becomes a member of the workspace above it.",
        group: Group::Project,
        hidden: false,
        options: &CREATE,
        args: &[Arg {
            name: "path",
            summary: "The new directory",
            required: true,
            values: &[],
            rest: false,
            many: false,
        }],
        subcommands: &[],
    },
    Command {
        name: "import",
        summary: "Write native manifests for a Cargo workspace",
        detail: "",
        group: Group::Project,
        hidden: false,
        options: &[
            Opt {
                long: "check",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Build once in a private copy with the machine store",
            },
            Opt {
                long: "trial",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Measure fetch, builds, reuse, and a leaf edit in a private copy with an empty store",
            },
            Opt {
                long: "apply-fixes",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Apply supported task commands and dependency schedules without a terminal prompt",
            },
        ],
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "export",
        summary: "Write the Cargo files of the project",
        detail: "The native files of the project are the source.",
        group: Group::Project,
        hidden: false,
        options: &[
            Opt {
                long: "check",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Write no file, and fail when a Cargo file that git tracks differs from its export",
            },
            LOCKED,
        ],
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "build",
        summary: "Build the project",
        detail: TRIAL,
        group: Group::Build,
        hidden: false,
        options: &BUILD,
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "check",
        summary: "Check the project",
        detail: TRIAL,
        group: Group::Build,
        hidden: false,
        options: &CHECK,
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "run",
        summary: "Build a binary and run it",
        detail: TRIAL,
        group: Group::Build,
        hidden: false,
        options: &RUN,
        args: &[Arg {
            name: "args",
            summary: "The arguments of the program, after `--`",
            required: false,
            values: &[],
            rest: true,
            many: false,
        }],
        subcommands: &[],
    },
    Command {
        name: "install",
        summary: "Install a personal tool or prepare this checkout",
        detail: "With a package, install its executable for this user. With no package, fetch the project and build its tools without publishing names.",
        group: Group::Setup,
        hidden: false,
        options: &[LOCKED, RUN[10], TOOL_PLAN],
        args: &[Arg {
            required: false,
            summary: "A package name, optionally followed by @ and a version requirement",
            ..TOOL_PACKAGE
        }],
        subcommands: &[],
    },
    Command {
        name: "uninstall",
        summary: "Remove a personal tool and its previous version",
        detail: "",
        group: Group::Setup,
        hidden: false,
        options: &[TOOL_PLAN],
        args: &[TOOL_PACKAGE],
        subcommands: &[],
    },
    Command {
        name: "tool",
        summary: "Run a tool or manage personal installations",
        detail: "Each tool builds for the host with its own locked dependencies.",
        group: Group::Build,
        hidden: false,
        options: &[],
        args: &[],
        subcommands: &[
            Command {
                name: "run",
                summary: "Run a declared tool or a disposable package",
                detail: "",
                group: Group::Build,
                hidden: false,
                options: &[LOCKED, RUN[10], TOOL_PLAN],
                args: &[
                    Arg {
                        name: "package",
                        summary: "The tool package, optionally followed by @ and an exact version",
                        required: true,
                        values: &[],
                        rest: false,
                        many: false,
                    },
                    Arg {
                        name: "args",
                        summary: "Arguments to pass after `--`",
                        required: false,
                        values: &[],
                        rest: true,
                        many: false,
                    },
                ],
                subcommands: &[],
            },
            Command {
                name: "list",
                summary: "List personal tools and their executable paths",
                detail: "",
                group: Group::Setup,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "update",
                summary: "Update a personal tool",
                detail: "Keep the original version requirement and executable name.",
                group: Group::Setup,
                hidden: false,
                options: &[TOOL_PLAN],
                args: &[TOOL_PACKAGE],
                subcommands: &[],
            },
            Command {
                name: "rollback",
                summary: "Restore the previous personal tool",
                detail: "",
                group: Group::Setup,
                hidden: false,
                options: &[TOOL_PLAN],
                args: &[TOOL_PACKAGE],
                subcommands: &[],
            },
            Command {
                name: "install",
                summary: "Copy project tools into the store's bin directory",
                detail: "Legacy command. Use `sr install` for a checkout, or `sr install <package>` for a personal tool.",
                group: Group::Build,
                hidden: false,
                options: &[LOCKED, RUN[10], TOOL_PLAN],
                args: &[Arg {
                    name: "package",
                    summary: "The tool package, optionally followed by @ and an exact version",
                    required: false,
                    values: &[],
                    rest: false,
                    many: false,
                }],
                subcommands: &[],
            },
        ],
    },
    Command {
        name: "test",
        summary: "Build the tests and run them",
        detail: TRIAL,
        group: Group::Build,
        hidden: false,
        options: TEST,
        args: &[
            Arg {
                name: "selector",
                summary: "Terms that select the tests, such as `crate:main`, `kind:doctest`, `!test:slow*`, or a \
                          part of a name",
                required: false,
                values: &[],
                rest: false,
                many: true,
            },
            Arg {
                name: "args",
                summary: "The arguments of each test harness, after `--`",
                required: false,
                values: &[],
                rest: true,
                many: false,
            },
        ],
        subcommands: &[],
    },
    Command {
        name: "bench",
        summary: "Build the benches and run each one alone",
        detail: "",
        group: Group::Build,
        hidden: false,
        options: &BENCH,
        args: &[Arg {
            name: "args",
            summary: "The arguments of each bench, after `--`",
            required: false,
            values: &[],
            rest: true,
            many: false,
        }],
        subcommands: &[],
    },
    Command {
        name: "fuzz",
        summary: "Fuzz each fuzz crate",
        detail: "The build uses the coverage of libFuzzer and a sanitizer. A run fuzzes each crate, runs one input, \
                 or minimizes each corpus.",
        group: Group::Build,
        hidden: false,
        options: &FUZZ,
        args: &[Arg {
            name: "crate",
            summary: "A fuzz crate to fuzz (each fuzz crate of the root packages when none), or the one fuzz crate \
                      of `--input`",
            required: false,
            values: &[],
            rest: false,
            many: true,
        }],
        subcommands: &[],
    },
    Command {
        name: "doc",
        summary: "Document the project with rustdoc",
        detail: TRIAL,
        group: Group::Build,
        hidden: false,
        options: &DOC,
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "fmt",
        summary: "Format each crate of the project",
        detail: "The native formatter runs, also in a Cargo checkout before import. `[format] engine = \"rustfmt\"` in the root \
                 `subrosa.toml` selects the rustfmt of the toolchain.",
        group: Group::Build,
        hidden: false,
        options: &[
            Opt {
                long: "check",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Change no file, and fail when a crate needs formatting",
            },
            Opt {
                long: "stdin",
                short: None,
                value: Some("path"),
                values: &[],
                repeatable: false,
                summary: "Print standard input as `sr fmt` formats the file or directory `path`. For \
                          `rust-analyzer.rustfmt.overrideCommand`, give `.`",
            },
            Opt {
                summary: "Each crate of the project (the default)",
                ..WORKSPACE
            },
        ],
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "fix",
        summary: "Write each confirmed fix, then check again",
        detail: "Every required context must confirm a fix. The command then checks each context again.",
        group: Group::Build,
        hidden: false,
        options: &FIX,
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "audit",
        summary: "Check locked dependencies without building",
        detail: "Check the native workspace policy or inspect a Cargo workspace in place. An unsupported Cargo policy stops the audit. Use --file or --binary for registry advisories alone.",
        group: Group::Build,
        hidden: false,
        options: &[
            Opt {
                long: "refresh",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Refresh RustSec in the store before the check. Keep an explicit workspace pin",
            },
            Opt {
                long: "file",
                short: None,
                value: Some("Cargo.lock"),
                values: &[],
                repeatable: false,
                summary: "Check only registry advisories in this Cargo lockfile. Skip workspace policy and yanks",
            },
            Opt {
                long: "binary",
                short: None,
                value: Some("path"),
                values: &[],
                repeatable: false,
                summary: "Check crates.io entries in a cargo-auditable inventory without running the binary",
            },
            Opt {
                long: "advisory-verifier",
                short: None,
                value: Some("publisher"),
                values: &[],
                repeatable: false,
                summary: "Print the public verifier for the advisory signing seed and publisher",
            },
            Opt {
                long: "link-verifier",
                short: None,
                value: Some("publisher"),
                values: &[],
                repeatable: false,
                summary: "Print the release verifier for a trusted link signing job",
            },
            Opt {
                long: "sign-link",
                short: None,
                value: Some("receipt"),
                values: &[],
                repeatable: false,
                summary: "Verify linked objects and publish the receipt for --binary in a release job",
            },
            Opt {
                long: "link-receipt",
                short: None,
                value: Some("receipt"),
                values: &[],
                repeatable: false,
                summary: "Check --binary against its signed link map and the project license policy",
            },
            Opt {
                long: "review-verifier",
                short: None,
                value: Some("auditor"),
                values: &[],
                repeatable: false,
                summary: "Print the public verifier for a review signing seed and auditor",
            },
            Opt {
                long: "sign-review",
                short: None,
                value: Some("body"),
                values: &[],
                repeatable: false,
                summary: "Sign one version review in a trusted job and write the note to standard output",
            },
            Opt {
                long: "publish-advisories",
                short: None,
                value: Some("body"),
                values: &[],
                repeatable: false,
                summary: "Verify the staged archives and sign the advisory set in a trusted job",
            },
            Opt {
                long: "deny-exit-code",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Return cargo-deny exit bits for errors in advisories (1), bans (2), licenses (4) and sources (8)",
            },
        ],
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "ci",
        summary: "Run each required check",
        detail: "In a Cargo workspace, `sr ci` runs check and test for every member. Native projects take the checks from `[policy] required`.",
        group: Group::Build,
        hidden: false,
        options: &CI,
        args: &[],
        subcommands: &[Command {
            name: "verify",
            summary: "Check that shard records cover a plan",
            detail: "The records must cover each assignment of the plan.",
            group: Group::Build,
            hidden: false,
            options: &[
                Opt {
                    long: "base",
                    short: None,
                    value: Some("record"),
                    values: &[],
                    repeatable: true,
                    summary: "Compare with this shard record of the base commit, and name each failure that it has \
                              too",
                },
                Opt {
                    long: "native",
                    short: None,
                    value: None,
                    values: &[],
                    repeatable: false,
                    summary: "Require that each shard of a bundle ran on a host of its target",
                },
            ],
            args: &[
                Arg {
                    name: "plan",
                    summary: "The JSON output of `sr ci --plan`, or a bundle of `sr test --bundle`",
                    required: true,
                    values: &[],
                    rest: false,
                    many: false,
                },
                Arg {
                    name: "record",
                    summary: "The JSON output of `sr ci --partition` for a shard of the plan",
                    required: false,
                    values: &[],
                    rest: false,
                    many: true,
                },
            ],
            subcommands: &[],
        }],
    },
    Command {
        name: "preinstantiate",
        summary: "Preview a helper that compiles selected async methods",
        detail: "The helper is private. The JSON output gives the edit set for `sr test --edits`.",
        group: Group::Build,
        hidden: false,
        options: &[Opt {
            long: "output",
            short: None,
            value: Some("file"),
            values: &[],
            repeatable: false,
            summary: "Save the exact edit set to a new file for `sr test --edits`",
        }],
        args: &[
            Arg {
                name: "crate-root",
                summary: "The consuming library or binary source file",
                required: true,
                values: &[],
                rest: false,
                many: false,
            },
            Arg {
                name: "method",
                summary: "A direct dependency method as dependency::Type::method/N (count self among the arguments)",
                required: true,
                values: &[],
                rest: false,
                many: true,
            },
        ],
        subcommands: &[],
    },
    Command {
        name: "self",
        summary: "Manage the installed sr executable",
        detail: "",
        group: Group::Setup,
        hidden: false,
        options: &[],
        args: &[],
        subcommands: &[
            Command {
                name: "update",
                summary: "Install a verified release",
                detail: "Run `sr self rollback` to restore the previous executable.",
                group: Group::Setup,
                hidden: false,
                options: &[],
                args: &[Arg {
                    name: "version",
                    summary: "Version of the release. The default is the latest release",
                    required: false,
                    values: &[],
                    rest: false,
                    many: false,
                }],
                subcommands: &[],
            },
            Command {
                name: "rollback",
                summary: "Restore the previous release",
                detail: "",
                group: Group::Setup,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            },
        ],
    },
    Command {
        name: "query",
        summary: "Show the facts of the project",
        detail: "",
        group: Group::Inspect,
        hidden: false,
        options: &[
            Opt {
                long: "package",
                short: Some('p'),
                value: Some("name"),
                values: &[],
                repeatable: false,
                summary: "Only this package",
            },
            Opt {
                long: "crate",
                short: None,
                value: Some("name"),
                values: &[],
                repeatable: false,
                summary: "Only crates with this name",
            },
            Opt {
                long: "field",
                short: None,
                value: Some("field"),
                values: crate::view::FIELDS,
                repeatable: false,
                summary: "Only this field of each package",
            },
            Opt {
                long: "target",
                short: None,
                value: Some("target"),
                values: &[],
                repeatable: false,
                summary: "Only dependencies that can apply on this target",
            },
            Opt {
                long: "view",
                short: None,
                value: Some("view"),
                values: &["declared", "resolved", "contexts", "skeleton"],
                repeatable: false,
                summary: "Declared facts, resolved locks, required feature contexts, or the files of `sr build --deps`",
            },
            Opt {
                long: "out",
                short: None,
                value: Some("dir"),
                values: &[],
                repeatable: false,
                summary: "The directory that `--view skeleton` writes its files to",
            },
            EXPLAIN,
        ],
        args: &[],
        subcommands: &[
            Command {
                name: "evidence",
                summary: "Show known compiler facts and missing work",
                detail: "The command compiles nothing.",
                group: Group::Inspect,
                hidden: false,
                options: &EVIDENCE,
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "invariants",
                summary: "Check the invariants of each package",
                detail: "The command reads the retained facts and compiles nothing.",
                group: Group::Inspect,
                hidden: false,
                options: &INVARIANTS,
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "config",
                summary: "Show the effective configuration",
                detail: "",
                group: Group::Inspect,
                hidden: false,
                options: &[Opt {
                    summary: "Show where each value comes from",
                    ..EXPLAIN
                }],
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "toolchain",
                summary: "Show the selected Rust toolchain",
                detail: "",
                group: Group::Inspect,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "inventory",
                summary: "Print the packages of the locks",
                detail: "The output is one document that dependency tools read.",
                group: Group::Inspect,
                hidden: false,
                options: &[LOCKED, LOCK],
                args: &[Arg {
                    name: "format",
                    summary: "The document to print",
                    required: true,
                    values: &["github", "cyclonedx", "spdx"],
                    rest: false,
                    many: false,
                }],
                subcommands: &[],
            },
            Command {
                name: "timings",
                summary: "Show the timings of the last build",
                detail: "",
                group: Group::Inspect,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            },
        ],
    },
    Command {
        name: "why",
        summary: "Explain a plan or a build",
        detail: "The answer tells why a plan has something, or why a build ran it.",
        group: Group::Inspect,
        hidden: false,
        options: &[],
        args: &[],
        subcommands: &[
            Command {
                name: "feature",
                summary: "Show why each unit has a feature",
                detail: "",
                group: Group::Inspect,
                hidden: false,
                options: PLAN.split_at(10).0,
                args: &[Arg {
                    name: "feature",
                    summary: "A feature, as `package/feature` or `feature`",
                    required: true,
                    values: &[],
                    rest: false,
                    many: false,
                }],
                subcommands: &[],
            },
            Command {
                name: "lock",
                summary: "Show what a resolve would change, and why",
                detail: "",
                group: Group::Inspect,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "package",
                summary: "Show why the lock has a package",
                detail: "The answer also tells why the package has its version.",
                group: Group::Inspect,
                hidden: false,
                options: &[],
                args: &[Arg {
                    name: "name",
                    summary: "A package of a lock",
                    required: true,
                    values: &[],
                    rest: false,
                    many: false,
                }],
                subcommands: &[],
            },
            Command {
                name: "reuse",
                summary: "Explain test reuse in the last recorded selection",
                detail: "Use a test name or the selectors of `sr test` to identify one case. With no selector, show every decision. The report uses the inputs at execution time. It groups added, removed and changed variable names when available. It shows no values.",
                group: Group::Inspect,
                hidden: false,
                options: &[],
                args: &[Arg {
                    name: "selector",
                    summary: "A test name or selectors such as package:app crate:parser test:reads",
                    required: false,
                    values: &[],
                    rest: false,
                    many: true,
                }],
                subcommands: &[],
            },
            Command {
                name: "rebuild",
                summary: "Show why the last build ran a crate",
                detail: "The answer gives the cause of each action of the crate.",
                group: Group::Inspect,
                hidden: false,
                options: &[],
                args: &[Arg {
                    name: "crate",
                    summary: "A crate of the last build",
                    required: true,
                    values: &[],
                    rest: false,
                    many: false,
                }],
                subcommands: &[],
            },
        ],
    },
    Command {
        name: "editor",
        summary: "Give an editor what a file needs",
        detail: "",
        group: Group::Inspect,
        hidden: false,
        options: &[],
        args: &[],
        subcommands: &[
            Command {
                name: "project",
                summary: "Print the rust-analyzer project of a file",
                detail: "The project file holds the packages of the file.",
                group: Group::Inspect,
                hidden: false,
                options: &[],
                args: &EDITOR,
                subcommands: &[],
            },
            Command {
                name: "check",
                summary: "Check the packages of a file",
                detail: "The command prints each rustc diagnostic once. A JSON request with path and version reads the unsaved buffer from standard input.",
                group: Group::Inspect,
                hidden: false,
                options: &[Opt {
                    long: "timeout-ms",
                    short: None,
                    value: Some("n"),
                    values: &[],
                    repeatable: false,
                    summary: "Limit a versioned check to 1 through 900000 milliseconds (default 900000)",
                }],
                args: &EDITOR,
                subcommands: &[],
            },
        ],
    },
    Command {
        name: "lock",
        summary: "Resolve each domain and write its lock",
        detail: "A lock that records the current inputs stays as it is.",
        group: Group::Dependencies,
        hidden: false,
        options: &[LOCKED],
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "update",
        summary: "Take newer versions of locked packages",
        detail: "Named packages update together. With no name, all packages update.",
        group: Group::Dependencies,
        hidden: false,
        options: &[
            ENTRY[0],
            Opt {
                long: "list",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "List locked packages and their RustSec advisories as JSON",
            },
            Opt {
                long: "advisory",
                short: None,
                value: Some("id"),
                values: &[],
                repeatable: false,
                summary: "Take the smallest permitted fix for this RustSec advisory",
            },
            Opt {
                long: "precise",
                short: None,
                value: Some("version|revision"),
                values: &[],
                repeatable: false,
                summary: "Take this version of the package, or this revision of its git source",
            },
        ],
        args: &[Arg {
            name: "package",
            summary: "The packages whose versions can move",
            required: false,
            values: &[],
            rest: false,
            many: true,
        }],
        subcommands: &[],
    },
    Command {
        name: "add",
        summary: "Add dependencies to a manifest, then lock",
        detail: "The edit keeps each other byte of the manifest.",
        group: Group::Dependencies,
        hidden: false,
        options: &ADD,
        args: &[Arg {
            name: "dep",
            summary: "A dependency: `name`, or `name@requirement`",
            required: true,
            values: &[],
            rest: false,
            many: true,
        }],
        subcommands: &[],
    },
    Command {
        name: "remove",
        summary: "Remove dependencies from a manifest, then lock",
        detail: "The command also removes the feature entries that name them.",
        group: Group::Dependencies,
        hidden: false,
        options: &ENTRY,
        args: &[Arg {
            name: "dep",
            summary: "The name of a dependency",
            required: true,
            values: &[],
            rest: false,
            many: true,
        }],
        subcommands: &[],
    },
    Command {
        name: "fetch",
        summary: "Fetch each source and toolchain into the store",
        detail: "The store then holds what a build can need, so the project builds offline.",
        group: Group::Dependencies,
        hidden: false,
        options: &[LOCKED],
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "vendor",
        summary: "Write locked sources into the vendor directory",
        detail: "Each build then reads that directory.",
        group: Group::Dependencies,
        hidden: false,
        options: &[LOCKED],
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "package",
        summary: "Write the archive of each package",
        detail: "Each archive is for the registry of its package. It holds the files of the commit, without the hidden \
                 ones. The command stops when one of them differs from the commit. `include` and `exclude` of \
                 `[package]` select other files with the patterns of a `.gitignore`.",
        group: Group::Publish,
        hidden: false,
        options: &[
            Opt {
                long: "package",
                short: Some('p'),
                value: Some("name"),
                values: &[],
                repeatable: true,
                summary: "A package to archive (the member of this directory, else each member with `publish`)",
            },
            REGISTRY,
            Opt {
                long: "list",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Print the files of each archive, and write no archive",
            },
            ALLOW_DIRTY,
            Opt {
                long: "no-verify",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Do not build each archive as a consumer gets it",
            },
        ],
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "publish",
        summary: "Publish each package to its registry",
        detail: "The command packages each package and sends each archive once. Then it waits for the index of the \
                 registry.",
        group: Group::Publish,
        hidden: false,
        options: &[
            Opt {
                long: "package",
                short: Some('p'),
                value: Some("name"),
                values: &[],
                repeatable: true,
                summary: "A package to publish (the member of this directory, else each member with `publish`)",
            },
            REGISTRY,
            TOKEN,
            ALLOW_DIRTY,
            Opt {
                long: "no-verify",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Do not build each archive as a consumer gets it",
            },
        ],
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "yank",
        summary: "Yank a version of a package",
        detail: "`--undo` takes the yank back. The command waits for the index of the registry.",
        group: Group::Publish,
        hidden: false,
        options: &[
            Opt {
                long: "undo",
                short: None,
                value: None,
                values: &[],
                repeatable: false,
                summary: "Take the yank of the version back",
            },
            REGISTRY,
            TOKEN,
        ],
        args: &[Arg {
            name: "name@version",
            summary: "The version to yank",
            required: true,
            values: &[],
            rest: false,
            many: false,
        }],
        subcommands: &[],
    },
    Command {
        name: "help",
        summary: "Show help for subrosa or a command",
        detail: "",
        group: Group::Help,
        hidden: false,
        options: &[],
        args: &[Arg {
            name: "command",
            summary: "The command to describe",
            required: false,
            values: &[],
            rest: false,
            many: true,
        }],
        subcommands: &[],
    },
    Command {
        name: "explain",
        summary: "Explain a diagnostic code",
        detail: "",
        group: Group::Help,
        hidden: false,
        options: &[],
        args: &[Arg {
            name: "code",
            summary: "A diagnostic code, such as SR0002",
            required: true,
            values: &[],
            rest: false,
            many: false,
        }],
        subcommands: &[],
    },
    Command {
        name: "report",
        summary: "Print a report of a problem and the link to file it",
        detail: "The report holds the version and the revision of `sr`, the target, the OS and its version, the CPUs, \
                 the memory and its limit, the glibc version, the state of the write rule, the code that you give, \
                 and the source location of a panic of `sr`. It holds no path, argument, name, or value of your project or environment. Nothing leaves the \
                 machine until you open the link, which fills in the problem form of subrosa on GitHub.",
        group: Group::Help,
        hidden: false,
        options: &[],
        args: &[Arg {
            name: "code",
            summary: "The diagnostic code of the problem, such as SR9001",
            required: false,
            values: &[],
            rest: false,
            many: false,
        }],
        subcommands: &[],
    },
    Command {
        name: "skill",
        summary: "Manage the bundled migration skill",
        detail: "",
        group: Group::Setup,
        hidden: false,
        options: &[],
        args: &[],
        subcommands: &[Command {
            name: "install",
            summary: "Install the migration skill in this project",
            detail: "Install the bundled skill and register it in each existing root AGENTS.md and CLAUDE.md. \
                     When both are absent, create AGENTS.md for the shared install or CLAUDE.md for Claude Code. \
                     Run in a Git checkout or the intended project directory. Existing skill files must match the bundle.",
            group: Group::Setup,
            hidden: false,
            options: &[Opt {
                long: "agent",
                short: None,
                value: Some("agent"),
                values: &["codex", "claude-code"],
                repeatable: false,
                summary: "Use .agents/skills for codex (default) or .claude/skills for claude-code",
            }],
            args: &[],
            subcommands: &[],
        }],
    },
    Command {
        name: "completions",
        summary: "Print a shell completion script",
        detail: "",
        group: Group::Setup,
        hidden: false,
        options: &[],
        args: &[Arg {
            name: "shell",
            summary: "The shell to complete for",
            required: true,
            values: &["bash", "zsh", "fish", "powershell"],
            rest: false,
            many: false,
        }],
        subcommands: &[],
    },
    Command {
        name: "clean",
        summary: "Remove the build state of this workspace",
        detail: "The command removes the state, the incremental slots, and `target/`. In a Cargo checkout with no \
                 `subrosa.toml`, it removes the output directory of the trial, and `target/` of Cargo stays. It keeps \
                 each output that the store shares.",
        group: Group::Setup,
        hidden: false,
        options: &[],
        args: &[],
        subcommands: &[],
    },
    Command {
        name: "toolchain",
        summary: "Manage Rust installations",
        detail: "",
        group: Group::Setup,
        hidden: false,
        options: &[],
        args: &[],
        subcommands: &[
            Command {
                name: "list",
                summary: "Show Rust installations and their workspaces offline",
                detail: "Show the host, installed targets, components, last use and reclaimable bytes. Inside a workspace, show which installation it selects.",
                group: Group::Setup,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "keep",
                summary: "Keep a managed installation for offline use",
                detail: "Store collection keeps its distribution manifest, components and files.",
                group: Group::Setup,
                hidden: false,
                options: &[Opt {
                    long: "release",
                    summary: "Let the store collect this installation again",
                    ..OFFLINE
                }],
                args: &[INSTALLATION],
                subcommands: &[],
            },
            Command {
                name: "remove",
                summary: "Remove a managed installation, component or target",
                detail: "Give one installation ID or use `--unused`. Borrowed installations stay with their owners.",
                group: Group::Setup,
                hidden: false,
                options: &[
                    Opt {
                        long: "unused",
                        summary: "Remove installations without a known workspace or an offline retention request",
                        ..OFFLINE
                    },
                    Opt {
                        summary: "Preview removal and show the bytes that it can free",
                        ..RUST_PLAN
                    },
                    Opt {
                        summary: "Remove this optional component",
                        ..COMPONENT
                    },
                    Opt {
                        summary: "Remove this target library",
                        ..RUST_TARGET
                    },
                ],
                args: &[Arg {
                    required: false,
                    ..INSTALLATION
                }],
                subcommands: &[],
            },
            Command {
                name: "install",
                summary: "Install a Rust distribution in the machine store",
                detail: "Omit the channel to install the compiler and components of the current project.",
                group: Group::Setup,
                hidden: false,
                options: &[RUST_PLAN, COMPONENT, RUST_TARGET],
                args: &[Arg {
                    required: false,
                    ..CHANNEL
                }],
                subcommands: &[],
            },
            Command {
                name: "default",
                summary: "Select the fallback Rust channel for this user",
                detail: "Keep the exact release until `sr toolchain update --user`. A project selection takes precedence.",
                group: Group::Setup,
                hidden: false,
                options: &[RUST_PLAN],
                args: &[CHANNEL],
                subcommands: &[],
            },
            Command {
                name: "pin",
                summary: "Select a Rust channel for this project",
                detail: "Install the compiler before changing subrosa.toml and subrosa.lock.",
                group: Group::Setup,
                hidden: false,
                options: &[RUST_PLAN],
                args: &[CHANNEL],
                subcommands: &[],
            },
            Command {
                name: "update",
                summary: "Update the compiler within stable, beta or nightly",
                detail: "Keep all locked package versions. Use `pin` to change an exact release or dated nightly.",
                group: Group::Setup,
                hidden: false,
                options: &[
                    RUST_PLAN,
                    Opt {
                        long: "user",
                        summary: "Update the user default and leave the project unchanged",
                        ..RUST_PLAN
                    },
                ],
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "run",
                summary: "Run a tool from the selected compiler installation",
                detail: "Pass the tool's arguments after `--`. The shell keeps its current settings.",
                group: Group::Setup,
                hidden: false,
                options: &[],
                args: &[
                    Arg {
                        name: "tool",
                        summary: "The program to run",
                        required: true,
                        values: &[
                            "cargo",
                            "rustc",
                            "rustfmt",
                            "clippy-driver",
                            "cargo-clippy",
                            "rust-analyzer",
                        ],
                        rest: false,
                        many: false,
                    },
                    Arg {
                        name: "args",
                        summary: "Arguments after `--`",
                        required: false,
                        values: &[],
                        rest: true,
                        many: false,
                    },
                ],
                subcommands: &[],
            },
        ],
    },
    Command {
        name: "store",
        summary: "Manage the store of this machine",
        detail: "",
        group: Group::Setup,
        hidden: false,
        options: &[],
        args: &[],
        subcommands: &[
            Command {
                name: "gc",
                summary: "Remove what no workspace holds",
                detail: "The command then removes the oldest items until the store is in its budget.",
                group: Group::Setup,
                hidden: false,
                options: &[Opt {
                    long: "ci",
                    short: None,
                    value: None,
                    values: &[],
                    repeatable: false,
                    summary: "Keep outputs and records, and remove blobs and sources by age and budget, because CI \
                              fetches them again",
                }],
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "stats",
                summary: "Count the bytes of each store class",
                detail: "The classes are logical, physical, pinned, and reclaimable.",
                group: Group::Setup,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "publish",
                summary: "Publish signed team builds",
                detail: "Run this command in a separate signing job. The remote-stage setting names its handoff directory.",
                group: Group::Setup,
                hidden: false,
                options: &[Opt {
                    long: "verifier",
                    short: None,
                    value: Some("namespace"),
                    values: &[],
                    repeatable: false,
                    summary: "Print the public verifier for the signing seed and namespace",
                }],
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "verify",
                summary: "Verify each record, tree, and file",
                detail: "The command stops at the first one that does not verify.",
                group: Group::Setup,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            },
        ],
    },
    Command {
        name: "debug",
        summary: "Tools for developing subrosa",
        detail: "",
        group: Group::Debug,
        hidden: true,
        options: &[],
        args: &[],
        subcommands: &[
            Command {
                name: "hash",
                summary: "Print a file's content digest",
                detail: "",
                group: Group::Debug,
                hidden: false,
                options: &[],
                args: &[Arg {
                    name: "file",
                    summary: "The file to hash",
                    required: true,
                    values: &[],
                    rest: false,
                    many: false,
                }],
                subcommands: &[],
            },
            Command {
                name: "reference",
                summary: "Print a reference page as Markdown",
                detail: "",
                group: Group::Debug,
                hidden: false,
                options: &[Opt {
                    long: "site",
                    short: None,
                    value: Some("dir"),
                    values: &[],
                    repeatable: false,
                    summary: "Write the pages for the website below this directory, one file for each command or code",
                }],
                args: &[Arg {
                    name: "page",
                    summary: "The page to print",
                    required: true,
                    values: &["commands", "codes", "manifest-keys", "configuration", "environment"],
                    rest: false,
                    many: false,
                }],
                subcommands: &[],
            },
            Command {
                name: "schema",
                summary: "Print the JSON schema of `subrosa.toml`",
                detail: "",
                group: Group::Debug,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            },
            Command {
                name: "surface",
                summary: "Print the surface table as JSON",
                detail: "",
                group: Group::Debug,
                hidden: false,
                options: &[],
                args: &[],
                subcommands: &[],
            },
        ],
    },
    // Last, so that an option name that an earlier command has keeps its values in a completion script.
    CARGO,
];

/// The private command stays outside the release reference and the extension search.
#[cfg(feature = "toolchain")]
pub(in crate::cli) const LINT: Command = Command {
    name: "lint",
    summary: "Check authored Rust source without a build",
    detail: "Read subrosa.rules from the project root. Check one file or each workspace package.",
    group: Group::Build,
    hidden: true,
    options: &[
        Opt {
            long: "check",
            short: None,
            value: None,
            values: &[],
            repeatable: false,
            summary: "Run `sr check` first, and name each finding on which rsc and the compiler differ",
        },
        Opt {
            long: "compare",
            short: None,
            value: Some("rule"),
            values: &[],
            repeatable: true,
            summary: "Compare clippy::negative_feature_names or clippy::redundant_feature_names. Repeat to select both",
        },
        Opt {
            long: "list",
            short: None,
            value: None,
            values: &[],
            repeatable: false,
            summary: "List rules, groups, providers and project levels before source attributes",
        },
        Opt {
            long: "example",
            short: None,
            value: Some("rule"),
            values: &[],
            repeatable: false,
            summary: "Verify this rule on the file at its default level",
        },
        Opt {
            long: "expect",
            short: None,
            value: Some("start..end"),
            values: &[],
            repeatable: true,
            summary: "Expect this byte range for the example rule",
        },
    ],
    args: &[Arg {
        name: "file",
        summary: "One Rust source file in the project",
        required: false,
        values: &[],
        rest: false,
        many: false,
    }],
    subcommands: &[],
};

/// The protocol adapters of the editor preview. They stay out of the help list until the editor release.
#[cfg(feature = "editor")]
pub(in crate::cli) const LSP: Command = Command {
    name: "lsp",
    summary: "Serve the native Rust editor over standard input and output (preview)",
    detail: "",
    group: Group::Inspect,
    hidden: true,
    options: &[],
    args: &[],
    subcommands: &[],
};

#[cfg(feature = "editor")]
pub(in crate::cli) const CODE: Command = Command {
    name: "code",
    summary: "Read the compiler facts of saved code at one position",
    detail: "Give a file path or an editor request with path and version. The facts come from the saved check. The \
             first query for a toolchain builds its fact collector and checks the project again. No other query starts \
             a compile.",
    group: Group::Inspect,
    hidden: true,
    options: &[
        Opt {
            long: "operation",
            short: None,
            value: Some("name"),
            values: &[
                "definition",
                "type-definition",
                "references",
                "implementations",
                "callers",
                "callees",
                "hover",
                "symbols",
            ],
            repeatable: false,
            summary: "Select an operation",
        },
        Opt {
            long: "position",
            short: None,
            value: Some("line,column"),
            values: &[],
            repeatable: false,
            summary: "Select the name at this zero-based position",
        },
        Opt {
            long: "query",
            short: None,
            value: Some("text"),
            values: &[],
            repeatable: false,
            summary: "Find the symbols whose names hold these letters in order",
        },
        Opt {
            long: "encoding",
            short: None,
            value: Some("name"),
            values: &["utf-8", "utf-16"],
            repeatable: false,
            summary: "Use UTF-8 or UTF-16 columns (default UTF-16)",
        },
    ],
    args: &[Arg {
        name: "path",
        summary: "A Rust file or versioned editor request",
        required: true,
        rest: false,
        many: false,
        values: &[],
    }],
    subcommands: &[],
};

#[cfg(feature = "editor")]
pub(in crate::cli) const SYNTAX: Command = Command {
    name: "syntax",
    summary: "Read native Rust syntax for one saved file or draft",
    detail: "Give a file path or an editor request with path and version. A version reads the draft from standard input.",
    group: Group::Inspect,
    hidden: true,
    options: &[
        Opt {
            long: "operation",
            short: None,
            value: Some("name"),
            values: &["diagnostics", "format", "tokens", "folds", "symbols", "selection"],
            repeatable: false,
            summary: "Select a syntax operation (default diagnostics)",
        },
        Opt {
            long: "position",
            short: None,
            value: Some("line,column"),
            values: &[],
            repeatable: false,
            summary: "Select at this zero-based position",
        },
        Opt {
            long: "encoding",
            short: None,
            value: Some("name"),
            values: &["utf-8", "utf-16"],
            repeatable: false,
            summary: "Use UTF-8 or UTF-16 columns (default UTF-16)",
        },
        Opt {
            long: "timeout-ms",
            short: None,
            value: Some("n"),
            values: &[],
            repeatable: false,
            summary: "Limit a draft request to 1 through 900000 milliseconds",
        },
    ],
    args: &[Arg {
        name: "path",
        summary: "A Rust file or versioned editor request",
        required: true,
        rest: false,
        many: false,
        values: &[],
    }],
    subcommands: &[],
};
