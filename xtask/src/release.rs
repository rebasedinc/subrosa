//! `cargo xtask release` publishes one commit of `main`. This Mac controls each step, and GitHub holds no key.
//!
//! 1. No crate has an advisory, and the CI run of the commit must pass. It also builds and attests the six archives.
//! 2. This Mac checks the provenance of each archive and signs its checksum.
//! 3. `pre-release.yml` runs each of the [`CHECKS`] that has no pass yet, and again each job that got no machine. This Mac runs
//!    the full gate.
//! 4. The last agent run of the migration skill must cover the skill, and the files that an import and an export write.
//! 5. This Mac writes `report.json` from the results, and prints its counts beside those of the last release.
//! 6. This Mac puts the files in a draft, compares each checksum and publishes. GitHub creates the tag in the same call.
//!
//! A check that passed does not run again, so a second start continues after a failure.
//! Before the last call, GitHub has no tag and no public file. After it, the release is complete.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use subrosa::{
    digest::Sha256,
    format::{base64, json::Writer, tar},
    ops::release,
};

use crate::{
    compat, gate,
    run::{clear, commit, named, output, read, root, step, user_git, write},
};

/// The repository on GitHub.
const REPOSITORY: &str = "rebasedinc/subrosa";

/// The longest wait for a run. Each job ends in 45 minutes, but GitHub can hold it in a queue first.
const LIMIT: Duration = Duration::from_hours(3);

/// The pause between two questions to GitHub.
const PAUSE: Duration = Duration::from_secs(20);

/// The most attempts of a run whose jobs get no machine. Five jobs need a Mac, and GitHub can have one Mac for all of them.
const ATTEMPTS: u32 = 5;

/// One check of a candidate. Each of its jobs must pass before the publication.
struct Check {
    name: &'static str,
    /// The target of the archive that a job takes, its machine, and how many such jobs run.
    /// A machine with a `=` in its name comes from RunsOn.
    jobs: &'static [(&'static str, &'static str, u32)],
    inputs: Inputs,
    /// `pre-release.yml` runs it with bash in a checkout of `$COMMIT`. `archives` holds the signed archives, and
    /// `archives/subrosa-$TARGET` the content of the one that the job takes. `$PART` counts the jobs of one archive and machine
    /// from 1. `$SEED` is a number that each job has alone, and that changes with the inputs. The workflow keeps each file of
    /// `results`.
    command: &'static str,
}

/// What a pass covers, besides the row of the check.
enum Inputs {
    /// These archives alone. They hold the commit, so they cover each file of the checkout.
    Archives,
    /// The [`product`], and these files, which define the check. The pass counts for each commit with the same ones.
    Product(&'static [&'static str]),
}

/// The Linux machine of the `builds` check. 16 projects build at one time on it.
const BUILDS: &str = "family=c8a/cpu=32/ram=64/volume=200gb/spot=false/env=rebased-ci";

/// The inputs of a check that measures time or memory. The lab names its projects and its machine.
const MEASURED: Inputs = Inputs::Product(&[
    "benches",
    "xtask/src/bench.rs",
    "xtask/src/compat.rs",
    "xtask/src/lab.rs",
    "xtask/src/lab",
]);

const CHECKS: &[Check] = &[
    // An installation, an update, a rollback and a first project, as a user of each platform meets them.
    Check {
        name: "install",
        jobs: &[
            ("x86_64-unknown-linux-gnu", "ubuntu-24.04", 1),
            ("x86_64-unknown-linux-musl", "ubuntu-24.04", 1),
            ("aarch64-unknown-linux-gnu", "ubuntu-24.04-arm", 1),
            ("aarch64-unknown-linux-musl", "ubuntu-24.04-arm", 1),
            ("x86_64-pc-windows-msvc", "windows-2025", 1),
            ("aarch64-apple-darwin", "macos-latest", 1),
        ],
        inputs: Inputs::Archives,
        command: r#"sh .github/check-install archives "$COMMIT" "$TARGET""#,
    },
    // New inputs for each parser. No target holds code for one platform. A free machine compiles the targets for 15 minutes.
    Check {
        name: "fuzz",
        jobs: &[(
            "x86_64-unknown-linux-gnu",
            "family=c8a/cpu=16/ram=32/volume=80gb/spot=false/env=rebased-ci",
            1,
        )],
        inputs: Inputs::Product(&["fuzz", "xtask/src/fuzz.rs"]),
        command: r#".github/run-with-memory cargo xtask fuzz --all --seconds 120 --seed "$SEED""#,
    },
    // Parallel agents in worktrees of one project, against clean runs. The small store makes each run collect. It grows about
    // eight times slower on macOS.
    Check {
        name: "soak",
        jobs: &[
            ("aarch64-unknown-linux-gnu", "ubuntu-24.04-arm", 5),
            ("aarch64-unknown-linux-musl", "ubuntu-24.04-arm", 4),
            ("aarch64-apple-darwin", "macos-latest", 1),
        ],
        inputs: Inputs::Product(&["xtask/src/lab.rs", "xtask/src/soak.rs"]),
        command: r#"case "$TARGET" in *darwin) size=128MiB ;; *) size=1GiB ;; esac
export SUBROSA_STORE_SIZE=$size XDG_STATE_HOME="$PWD/results"
.github/run-with-memory cargo xtask soak --project semver --seed "$SEED" --hours 0.25 --least 40 \
  --sr "$PWD/archives/subrosa-$TARGET/sr""#,
    },
    // Real repositories keep their graph through an import and an export, and then build. Each system exposed defects of its
    // own. No pinned repository has a `configure` script, whose shell macOS protects, so two crates bring one. As on the Mac
    // of a user, another program changes the temporary directory while they build. No pinned repository has a runtime of
    // Polkadot, whose builder runs `$CARGO`, so a small one stands for it.
    Check {
        name: "migrate",
        jobs: &[
            ("x86_64-unknown-linux-gnu", "ubuntu-24.04", 3),
            ("x86_64-pc-windows-msvc", "windows-2025", 3),
            ("aarch64-apple-darwin", "macos-latest", 3),
        ],
        inputs: Inputs::Product(&["benches", "xtask/src/bench.rs", "xtask/src/compat.rs"]),
        command: r#"case "$TARGET $PART" in *darwin\ 1)
  for _ in {1..600}; do sleep 1; rmdir "$(mktemp -d)"; done &> /dev/null &
  cargo xtask migrate tikv-jemalloc-sys,libffi-sys --sr "archives/subrosa-$TARGET/sr" ;;
*linux-gnu\ 1)
  rustup target add wasm32-unknown-unknown
  cargo xtask migrate ./benches/compat/polkadot --sr "archives/subrosa-$TARGET/sr" ;;
esac
cargo xtask migrate "pinned:$PART/3" --sr "archives/subrosa-$TARGET/sr""#,
    },
    // `sr audit` misses no finding of cargo-deny or cargo-audit in the same repositories.
    Check {
        name: "audit",
        jobs: &[("x86_64-unknown-linux-gnu", "ubuntu-24.04", 1)],
        inputs: Inputs::Product(&[
            "benches",
            "xtask/src/bench.rs",
            "xtask/src/compat.rs",
            "xtask/src/toolchain.rs",
        ]),
        command: r#"cargo xtask tools supply-chain
cargo xtask supply-chain pinned --sr "archives/subrosa-$TARGET/sr""#,
    },
    // The builds and each test of Cargo and `sr` on the 1,000 crates with the most downloads and on real repositories. The
    // musl `sr` takes the last quarter of them, and Windows the first one on three machines. A build or a passed test that only
    // Cargo has stops a release. Each other difference only reports, and so does Buck2, which builds the crates on Linux.
    Check {
        name: "builds",
        jobs: &[
            ("x86_64-unknown-linux-gnu", BUILDS, 3),
            ("x86_64-unknown-linux-musl", BUILDS, 1),
            (
                "x86_64-pc-windows-msvc",
                "family=c8a/cpu=16/ram=32/image=windows25-full-x64/volume=200gb/spot=false/env=rebased-ci",
                3,
            ),
        ],
        inputs: Inputs::Product(&["benches", "xtask/src/bench.rs", "xtask/src/compat.rs"]),
        command: r#"case "$TARGET" in *musl) PART=4/4 ;; *windows*) PART=$((PART * 4 - 3))/12 ;; *) PART=$PART/4 ;; esac
cargo xtask compat build "list:$PART" --sr "archives/subrosa-$TARGET/sr""#,
    },
    // The dependency graphs of `sr`, Cargo and Buck2 for each crate of crates.io, and the tests of 50 crates with two graphs.
    // A graph that only Cargo has stops a release too.
    Check {
        name: "resolve",
        jobs: &[(
            "aarch64-unknown-linux-gnu",
            "family=r8g/cpu=32/ram=256/image=ubuntu24-full-arm64/volume=128gb/spot=false/env=rebased-ci",
            1,
        )],
        inputs: Inputs::Product(&[
            "benches",
            "tools/resolve-compare",
            "xtask/src/bench.rs",
            "xtask/src/compat.rs",
        ]),
        command: r#"cargo xtask resolve-compare --sr "archives/subrosa-$TARGET/sr""#,
    },
    // The time, CPU time and disk space of the candidate against those of the last release, beside Cargo. It stops a release only
    // for a slowdown above 10% that a second run repeats. Each step takes longer on Windows, so each project has a machine there.
    Check {
        name: "benchmark",
        jobs: &[
            (
                "x86_64-unknown-linux-gnu",
                "family=c8a/cpu=8/ram=16/volume=80gb/spot=false/env=rebased-ci",
                1,
            ),
            (
                "aarch64-unknown-linux-gnu",
                "family=c8g/cpu=8/ram=16/image=ubuntu24-full-arm64/volume=80gb/spot=false/env=rebased-ci",
                1,
            ),
            (
                "x86_64-pc-windows-msvc",
                "family=c8a/cpu=8/ram=16/image=windows25-full-x64/volume=80gb/spot=false/env=rebased-ci",
                2,
            ),
        ],
        inputs: MEASURED,
        command: r#"export SUBROSA_INSTALL="$(pwd -W 2>/dev/null || pwd)/last"
latest=https://github.com/rebasedinc/subrosa/releases/latest/download
if [ "$RUNNER_OS" = Windows ]; then
  powershell -NoProfile -NonInteractive -Command "irm $latest/install.ps1 | iex"
  case "$PART" in 1) project=ripgrep ;; *) project=tokio ;; esac
  cargo xtask benchmark last/sr "$project" --sr "archives/subrosa-$TARGET/sr"
else
  curl -fsSL "$latest/install.sh" | sh
  .github/run-with-memory --benchmark cargo xtask benchmark last/sr --sr "archives/subrosa-$TARGET/sr"
fi"#,
    },
    // What one pull request costs with `sr` and with the commands that most teams run in CI. It stops a release for a planted
    // defect that `sr` does not report or for fewer tests than Cargo runs, not for a cost.
    Check {
        name: "pull-request",
        jobs: &[("x86_64-unknown-linux-gnu", "ubuntu-24.04", 2)],
        inputs: MEASURED,
        command: r#"case "$PART" in 1) project=ripgrep ;; *) project=tokio ;; esac
.github/run-with-memory --benchmark cargo xtask compat pull-request "$project" --sr "archives/subrosa-$TARGET/sr""#,
    },
    // The answers, the time and the memory of `sr lsp`, rust-analyzer and Rust Glancer. It stops a release for a crash of
    // `sr lsp`, or for an answer that a new `sr lsp` does not give.
    Check {
        name: "editor",
        jobs: &[(
            "x86_64-unknown-linux-gnu",
            "family=c8a/cpu=16/ram=32/volume=80gb/spot=false/env=rebased-ci",
            2,
        )],
        inputs: MEASURED,
        command: r#"case "$PART" in 1) projects=uv ;; *) projects="ripgrep tokio" ;; esac
cargo xtask compat editor $projects --sr "archives/subrosa-$TARGET/sr""#,
    },
    // The texts of `sr fmt` and `cargo fmt`, and what a run needs. It stops a release for a lost word, a second run that changes
    // a file, a listed defect of rustfmt, a need for a toolchain, or more than half of the CPU time of `cargo fmt`. `results.py`
    // also compares the texts with the last release.
    Check {
        name: "format",
        jobs: &[("x86_64-unknown-linux-gnu", "ubuntu-24.04", 2)],
        inputs: MEASURED,
        command: r#"case "$PART" in 1) repositories="tokio zed" ;; *) repositories=uv ;; esac
.github/run-with-memory --benchmark cargo xtask compat format "list:$PART/2" $repositories --sr "archives/subrosa-$TARGET/sr""#,
    },
];

/// The jobs whose results the release command reads: the files of each import, and the numbers of `report.json`.
const READ: &[&str] = &[
    "migrate x86_64-unknown-linux-gnu ",
    "builds ",
    "resolve ",
    "benchmark ",
    "pull-request ",
    "editor ",
    "format ",
];

/// The entries of the root that no archive is built from. Each other one is the product, so a new directory counts until
/// someone names it here. A text such as `README.md` never counts.
const OTHER: &[&str] = &[
    ".github",
    ".zed",
    "assets",
    "benches",
    "benchmarks",
    "docs",
    "editors",
    "fuzz",
    "installer",
    "registry",
    "scripts",
    "tests",
    "tools",
    "xtask",
];

/// The files outside the product that build an archive from it, or that run each check.
const RECIPE: &[&str] = &[
    ".github/actions/rust",
    ".github/gnu-release",
    ".github/run-with-memory",
    "xtask/src/dist.rs",
    "xtask/src/run.rs",
];

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let (early, args) = match args {
        [flag, rest @ ..] if flag == "--override" => (true, rest),
        rest => (false, rest),
    };
    let notes = match args {
        [] => None,
        [path] if read(path)?.trim().is_empty() => return Err(format!("{path} holds no release notes")),
        [path] => Some(fs::canonicalize(path).map_err(named(path))?),
        _ => return Err("usage: cargo xtask release [--override] [NOTES]".to_owned()),
    };
    if !cfg!(target_os = "macos") {
        return Err("a release starts on the Mac, because CI does not qualify macOS".to_owned());
    }
    let commit = commit()?.ok_or("a release requires a clean checkout")?;
    // Two starts at one time would both pay for each check that has no pass.
    let repository = user_git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let lock = File::open(&repository).map_err(named(&repository))?;
    lock.try_lock()
        .map_err(|error| format!("another `cargo xtask release` goes on: {error}"))?;
    user_git(&["fetch", "--quiet", "origin", "main"])?;
    user_git(&["merge-base", "--is-ancestor", &commit, "origin/main"])
        .map_err(|_| format!("`main` on GitHub does not hold {commit}"))?;
    let tag = format!("{}-v{}", subrosa::NAME, subrosa::VERSION);
    free(&tag, &commit)?;
    let drafts = api(
        "/releases?per_page=100",
        &format!(r#".[] | select(.tag_name == "{tag}").draft"#),
    )?;
    if drafts.lines().any(|draft| draft == "false") {
        return image(&commit, &tag);
    }
    if api("", ".permissions.admin")? != "true" {
        return Err(format!("only an administrator of {REPOSITORY} can publish a release"));
    }
    if api("/immutable-releases", ".enabled")? != "true" {
        return Err(
            "turn on immutable releases in the settings of the repository, so that no release changes".to_owned(),
        );
    }
    let key = user_git(&["config", "--path", "user.signingkey"])
        .map_err(|_| "set `user.signingkey` of Git to the public key file of the release key")?;
    // A wrong key must not stop the release after the wait for CI.
    sign(&root().join("target/dist/commit"), &commit, &key)?;
    // A pass has no date. An advisory of today can name a crate of the release, and the exception of a pass can have ended.
    gate::dependencies("advisories")?;
    step(
        "find each exception that ended",
        compat::python("results.py").arg("exceptions"),
    )?;
    let checked = compat::now()?;

    let ci = newest("ci.yml", &format!("branch=main&head_sha={commit}"))?;
    if ci.is_empty() {
        return Err(format!(
            "CI has no run for {commit}. It tests the last commit of each push. `gh workflow run ci.yml` tests the newest one"
        ));
    }
    if early {
        finished(&ci, Some("attest"))?;
    } else {
        finished(&ci, None).map_err(|error| {
            format!(
                "{error}\n`--override` starts the checks of the archives now. It publishes nothing before CI is green"
            )
        })?;
    }

    // A repeated CI run can hold other archives than the last start took.
    let dir = root().join("target/dist/archives");
    clear(&dir)?;
    step(
        "download the archives",
        gh().args(["run", "download", &ci, "--pattern", "archive-*", "--dir"])
            .arg(&dir),
    )?;
    let Signed {
        mut files,
        sums,
        signatures,
    } = archives(&dir, &commit, &key)?;
    let jobs = jobs(&commit, &sums)?;
    let passed = passes()?;
    let missing: Vec<_> = jobs.iter().filter(|job| !passed.contains_key(&job.name)).collect();
    let started = if missing.is_empty() {
        None
    } else {
        let fields = [
            ("commit", &*commit),
            ("run", &ci),
            ("signatures", &base64::encode(&signatures)),
            ("checks", &matrix(&missing)),
        ];
        Some(start("pre-release.yml", &fields)?)
    };
    // The gate of a later commit can pass while CI tests this one.
    let passed = || {
        user_git(&["reflog", "show", "--format=%H", gate::PASSED]).is_ok_and(|ids| ids.lines().any(|id| id == commit))
    };
    if !passed() {
        gate::run(&["--check".to_owned()])?;
        if !passed() {
            return Err("the checkout changed during the gate".to_owned());
        }
    }
    if let Some(id) = started {
        complete(&id)?;
    }
    if early {
        finished(&ci, None)?;
    }
    results(&jobs)?;
    step(
        "find the agent run of the migration skill",
        compat::python("skill.py").arg("check"),
    )?;
    files.extend(report(&dir, &commit, &ci, &checked)?);

    let Some(notes) = notes else {
        println!("{tag} is ready. `cargo xtask release NOTES` publishes it with the text of the file NOTES");
        return Ok(());
    };
    for _ in drafts.lines() {
        step(
            "delete the draft of an earlier start",
            gh().args(["release", "delete", &tag, "--yes"]),
        )?;
    }
    write(dir.join("sha256.sum"), sums)?;
    publish(&dir, &commit, &tag, &notes, files)?;
    image(&commit, &tag)
}

/// The six archives with their checksums and their signatures.
struct Signed {
    files: Vec<PathBuf>,
    /// The lines of `sha256.sum`.
    sums: String,
    /// The signatures alone, as a tar.
    signatures: Vec<u8>,
}

/// Signs the checksum of each archive in `dir`, after GitHub proves that CI built it from `commit` on `main`.
fn archives(dir: &Path, commit: &str, key: &str) -> Result<Signed, String> {
    let (mut files, mut sums) = (Vec::new(), String::new());
    let mut signatures = tar::Writer::new("signatures");
    // A tar takes its files in byte order.
    let mut targets = release::TARGETS;
    targets.sort_unstable();
    for target in targets {
        let name = release::archive(target);
        let archive = dir.join(format!("archive-{target}")).join(&name);
        let checksum = archive.with_added_extension("sha256");
        let signature = checksum.with_added_extension("sig");
        let line = release::checksum(&name, &Sha256::of(&fs::read(&archive).map_err(named(&archive))?));
        let mut provenance = gh();
        provenance.args(["attestation", "verify"]).arg(&archive).args([
            "--repo",
            REPOSITORY,
            "--signer-workflow",
            &format!("{REPOSITORY}/.github/workflows/ci.yml"),
            "--source-ref",
            "refs/heads/main",
            "--source-digest",
            commit,
        ]);
        step(&format!("check the provenance of {name}"), &mut provenance)?;
        signatures
            .file(&format!("{name}.sha256.sig"), false, &sign(&checksum, &line, key)?)
            .map_err(|error| format!("the signature of {name} {}", error.rule))?;
        sums += &line;
        files.extend([archive, checksum, signature]);
    }
    Ok(Signed {
        files,
        sums,
        signatures: signatures.finish(),
    })
}

/// Writes `text` to `path` and its signature beside it. The SSH agent holds the release key, and `key` is its public file.
fn sign(path: &Path, text: &str, key: &str) -> Result<Vec<u8>, String> {
    write(path, text)?;
    let signature = path.with_added_extension("sig");
    let mut signer = Command::new("ssh-keygen");
    signer
        .args([
            "-Y",
            "sign",
            "-f",
            key,
            "-n",
            release::NAMESPACE,
            "-O",
            "hashalg=sha256",
        ])
        .stdin(File::open(path).map_err(named(path))?)
        .stdout(File::create(&signature).map_err(named(&signature))?);
    step(&format!("sign {}", path.display()), &mut signer)?;
    let bytes = fs::read(&signature).map_err(named(&signature))?;
    if !release::verified(&bytes, text) {
        return Err("`user.signingkey` of Git is not the release key".to_owned());
    }
    Ok(bytes)
}

/// One job of [`CHECKS`].
struct Job {
    /// The name ends with a key: a hash of all that can change the result.
    name: String,
    /// The other values that `pre-release.yml` takes.
    fields: [(&'static str, String); 5],
}

/// Each job that a candidate must pass.
fn jobs(commit: &str, sums: &str) -> Result<Vec<Job>, String> {
    let product = product(commit)?;
    // GitHub starts the workflow of the newest `main`, not that of the commit.
    user_git(&["fetch", "--quiet", "origin", "main"])?;
    let workflow = objects("origin/main", &[".github/workflows/pre-release.yml"])?;
    let mut jobs = Vec::new();
    for check in CHECKS {
        let inputs = match check.inputs {
            Inputs::Archives => sums.to_owned(),
            Inputs::Product(files) => format!("{product}\n{}", objects(commit, files)?),
        };
        for &(target, runner, parts) in check.jobs {
            for part in 1..=parts {
                let share = format!("{part}/{parts}");
                let all = [&*inputs, &workflow, target, runner, &share, check.command].join("\n");
                let key = Sha256::of(all.as_bytes()).hex();
                // An artifact takes the name of its job, and that name can hold no `/`.
                let place = if parts == 1 {
                    String::new()
                } else {
                    format!("{part} of {parts} ")
                };
                let seed = u32::from_str_radix(key.digits(8), 16).map_err(|error| error.to_string())?;
                jobs.push(Job {
                    name: format!("{} {target} {place}{}", check.name, key.digits(12)),
                    fields: [
                        ("target", target.to_owned()),
                        ("runner", runner.to_owned()),
                        ("part", part.to_string()),
                        ("seed", seed.to_string()),
                        ("command", check.command.to_owned()),
                    ],
                });
            }
        }
    }
    Ok(jobs)
}

/// The JSON list that `pre-release.yml` takes.
fn matrix(jobs: &[&Job]) -> String {
    let mut list = Writer::new();
    list.array_start();
    for job in jobs {
        list.object_start();
        for (key, value) in [("name", &job.name)]
            .into_iter()
            .chain(job.fields.iter().map(|(key, value)| (*key, value)))
        {
            list.key(key);
            list.string(value);
        }
        list.object_end();
    }
    list.array_end();
    list.finish()
}

/// The run of each job of `pre-release.yml` that passed. This login started it on `main`. GitHub keeps the results of a job for
/// 90 days, and an older pass does not count.
fn passes() -> Result<BTreeMap<String, String>, String> {
    let login = output(gh().args(["api", "user", "--jq", ".login"]))?;
    let runs = api(
        &format!(
            "/actions/workflows/pre-release.yml/runs?branch=main&event=workflow_dispatch&actor={login}&per_page=100"
        ),
        r#".workflow_runs[] | select(.created_at > (now - 90 * 86400 | todate)) | "\(.id) \(.status)""#,
    )?;
    let mut passes = BTreeMap::new();
    for run in runs.lines() {
        let (id, status) = run.split_once(' ').unwrap_or((run, ""));
        // The run of an earlier start can still go on.
        if status != "completed" {
            ended(id, None)?;
        }
        let passed = api(
            &format!("/actions/runs/{id}/jobs?per_page=100"),
            r#".jobs[] | select(.conclusion == "success").name"#,
        )?;
        passes.extend(passed.lines().map(|job| (job.to_owned(), id.to_owned())));
    }
    Ok(passes)
}

/// Downloads what each job of [`READ`] wrote to `target/dist/results/<its run>/<its name>`.
fn results(jobs: &[Job]) -> Result<(), String> {
    let dir = root().join("target/dist/results");
    clear(&dir)?;
    let passes = passes()?;
    for Job { name, .. } in jobs {
        if !READ.iter().any(|check| name.starts_with(check)) {
            continue;
        }
        let run = passes.get(name).ok_or_else(|| format!("{name} has no pass"))?;
        step(
            &format!("download the results of {name}"),
            gh().args(["run", "download", run, "--name", name, "--dir"])
                .arg(dir.join(run).join(name)),
        )?;
    }
    Ok(())
}

/// Writes `report.json` and the complete rows beside it, and prints each count beside that of the last release. The CI run `ci`
/// built `archives`.
fn report(archives: &Path, commit: &str, ci: &str, checked: &str) -> Result<Vec<PathBuf>, String> {
    let dir = root().join("target/dist/report");
    clear(&dir)?;
    // The check `benchmark` compares with the same release. The first one with such a file finds none in the last one.
    let last = api(
        "/releases/latest",
        r#".tag_name, (.assets[].name | select(. == "report.json"))"#,
    )?;
    let (last, held) = last.split_once('\n').unwrap_or((&last, ""));
    if !held.is_empty() {
        step(
            &format!("download the counts of {last}"),
            gh().args(["release", "download", last, "--pattern", held, "--dir"])
                .arg(&dir),
        )?;
    }
    let (_, version) = last
        .rsplit_once("-v")
        .ok_or_else(|| format!("the last release has the tag {last}"))?;
    let runs = format!("{}/actions/runs", subrosa::REPOSITORY);
    step(
        "write the results of the release",
        compat::python("results.py")
            .arg(root().join("target/dist/results"))
            .args([archives, &dir])
            .args([subrosa::VERSION, commit, version, &tagged(last)?, &runs, ci, checked]),
    )?;
    Ok(["report.json", "resolution.csv.gz", "builds.jsonl.gz", "format.csv.gz"]
        .map(|name| dir.join(name))
        .into())
}

/// The Git objects of all that an archive of `commit` is built from.
fn product(commit: &str) -> Result<String, String> {
    let root = user_git(&["ls-tree", commit])?;
    let mut entries: Vec<_> = (root.lines())
        .filter(|entry| {
            let name = entry.rsplit('\t').next().unwrap_or_default();
            !OTHER.contains(&name) && !name.ends_with(".md")
        })
        .collect();
    let recipe = objects(commit, RECIPE)?;
    entries.push(&recipe);
    Ok(entries.join("\n"))
}

/// The Git object of each of `files` in `commit`. A name that the commit does not hold is an error.
fn objects(commit: &str, files: &[&str]) -> Result<String, String> {
    let names: Vec<_> = files.iter().map(|file| format!("{commit}:{file}")).collect();
    user_git(
        &(["rev-parse"].into_iter())
            .chain(names.iter().map(String::as_str))
            .collect::<Vec<_>>(),
    )
}

/// Publishes `files` with the sums and the installers. Only accounts with write access see the draft before the last call.
fn publish(dir: &Path, commit: &str, tag: &str, notes: &Path, mut files: Vec<PathBuf>) -> Result<(), String> {
    files.push(dir.join("sha256.sum"));
    for name in ["install.sh", "install.ps1"] {
        let path = dir.join(name);
        let file = File::create(&path).map_err(named(&path))?;
        let mut show = Command::new("git");
        show.args(["show", &format!("{commit}:installer/{name}")]);
        step(
            &format!("take {name} from the commit"),
            show.current_dir(root()).stdout(file),
        )?;
        files.push(path);
    }
    let mut create = gh();
    create.args(["release", "create", tag, "--draft", "--target", commit, "--title", tag]);
    step(
        "upload the files to a draft",
        create.arg("--notes-file").arg(notes).args(&files),
    )?;
    let mut sent = Vec::new();
    for path in &files {
        let digest = Sha256::of(&fs::read(path).map_err(named(path))?).hex();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        sent.push(format!("{name} sha256:{}", digest.digits(64)));
    }
    sent.sort_unstable();
    let held = api(
        "/releases?per_page=100",
        &format!(r#".[] | select(.tag_name == "{tag}").assets | map("\(.name) \(.digest)") | sort[]"#),
    )?;
    if !held.lines().eq(&sent) {
        return Err(format!(
            "the draft of {tag} does not hold the files of this Mac:\n{held}\nThis Mac has:\n{}",
            sent.join("\n")
        ));
    }
    // GitHub makes the tag in the next call, unless one exists.
    free(tag, commit)?;
    step(
        "publish the release",
        gh().args(["release", "edit", tag, "--draft=false", "--latest"]),
    )
}

/// Waits for `release.yml`, which packs the public release `tag` of `commit` in the container image.
fn image(commit: &str, tag: &str) -> Result<(), String> {
    let run = wait(Duration::from_mins(5), || {
        newest("release.yml", &format!("event=release&head_sha={commit}"))
    })?;
    finished(&run, None)?;
    println!("{}/releases/tag/{tag}", subrosa::REPOSITORY);
    Ok(())
}

/// The commit of `tag` on GitHub, or an empty text.
fn tagged(tag: &str) -> Result<String, String> {
    let line = user_git(&["ls-remote", "origin", &format!("refs/tags/{tag}")])?;
    Ok(line.split('\t').next().unwrap_or_default().to_owned())
}

/// Stops when `tag` is another commit than `commit` on GitHub.
fn free(tag: &str, commit: &str) -> Result<(), String> {
    let held = tagged(tag)?;
    if !held.is_empty() && held != commit {
        return Err(format!("{tag} is another commit. Raise the version in `subrosa.toml`"));
    }
    Ok(())
}

/// Starts `workflow` with `fields` on the newest `main`, and gives the run.
fn start(workflow: &str, fields: &[(&str, &str)]) -> Result<String, String> {
    let mut start = gh();
    start.args(["workflow", "run", workflow, "--ref", "main"]);
    for (name, value) in fields {
        start.args(["--raw-field", &format!("{name}={value}")]);
    }
    let address = output(&mut start)?;
    let (_, id) = (address.rsplit_once('/')).ok_or_else(|| format!("gh names no run: {address}"))?;
    Ok(id.to_owned())
}

/// The newest run of `workflow` that `query` takes, or an empty text.
fn newest(workflow: &str, query: &str) -> Result<String, String> {
    api(
        &format!("/actions/workflows/{workflow}/runs?per_page=1&{query}"),
        ".workflow_runs[].id",
    )
}

/// Waits for the end of the run `id` of `pre-release.yml`, which must pass. GitHub cancels a job that gets no machine in 15
/// minutes. That says nothing about the candidate, so such a job runs again. A job that had a machine must pass.
fn complete(id: &str) -> Result<(), String> {
    // GitHub can give the result of the last attempt for the run after the next one starts. So each question names its attempt.
    for attempt in 1..ATTEMPTS {
        let result = finished(&format!("{id}/attempts/{attempt}"), None);
        let jobs = format!("/actions/runs/{id}/attempts/{attempt}/jobs?per_page=100");
        let waited =
            r#"[.jobs[] | select(.conclusion != "success") | .conclusion == "cancelled" and .runner_name == ""] | all"#;
        if result.is_ok() || api(&jobs, waited)? != "true" {
            return result;
        }
        step(
            "repeat each job that got no machine",
            gh().args(["run", "rerun", id, "--failed"]),
        )?;
    }
    finished(&format!("{id}/attempts/{ATTEMPTS}"), None)
}

/// Waits for the end of the run or the attempt `id`, or of its job `job` alone. It must pass. The error names each job that did
/// not.
fn finished(id: &str, job: Option<&str>) -> Result<(), String> {
    let conclusion = ended(id, job)?;
    if conclusion == "success" {
        return Ok(());
    }
    let address = format!("{}/actions/runs/{id}", subrosa::REPOSITORY);
    let failed = api(
        &format!("/actions/runs/{id}/jobs?per_page=100"),
        r#".jobs[] | select(.conclusion | IN("success", "skipped", null) | not) | "\(.name): \(.html_url)""#,
    )?;
    let run = id.split('/').next().unwrap_or_default();
    Err(format!(
        "{address} ended with `{conclusion}`\n{failed}\nAfter a fault of a runner, use `gh run rerun {run} --failed`"
    ))
}

/// The conclusion of the run `id`, or of its job `job` alone, after its end.
fn ended(id: &str, job: Option<&str>) -> Result<String, String> {
    eprintln!("── wait for {}/actions/runs/{id}", subrosa::REPOSITORY);
    wait(LIMIT, || match job {
        None => api(&format!("/actions/runs/{id}"), r#".conclusion // """#),
        Some(job) => api(
            &format!("/actions/runs/{id}/jobs?per_page=100"),
            &format!(r#".jobs[] | select(.name == "{job}").conclusion // """#),
        ),
    })
}

/// Asks again until the answer holds text. The network can fail during a long wait, so an error does not end it.
fn wait(limit: Duration, ask: impl Fn() -> Result<String, String>) -> Result<String, String> {
    let started = Instant::now();
    while started.elapsed() < limit {
        match ask() {
            Ok(answer) if answer.is_empty() => {}
            Ok(answer) => return Ok(answer),
            Err(error) => eprintln!("{error}"),
        }
        thread::sleep(PAUSE);
    }
    Err(format!("GitHub gave no result in {} minutes", limit.as_secs() / 60))
}

/// What the filter `jq` takes from the answer of GitHub to `path` of the repository.
fn api(path: &str, jq: &str) -> Result<String, String> {
    output(gh().args(["api", &format!("repos/{REPOSITORY}{path}"), "--jq", jq]))
}

/// A command of the GitHub CLI for the repository.
fn gh() -> Command {
    let mut command = Command::new("gh");
    command.env("GH_REPO", REPOSITORY).current_dir(root());
    command
}
