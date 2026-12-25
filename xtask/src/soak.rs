//! `cargo xtask soak --seed <n> --hours <h> [--until <step>] [--least <n>] [--sr <path>] [--project <name>]`: the
//! weighted soak of parallel agent work. It drives one `sr`, the release `sr` of this checkout by default, through
//! the events of agents in worktrees of one corpus project ([`bench::CORPUS`], ripgrep by default). Each worktree and
//! each command share one store and one machine admission root. The pre-release runs it with the `sr` of each archive.
//!
//! The setup runs in the first worktree of the lab ([`bench::trial_worktrees`]). `cargo fetch` fills the archive cache
//! of the Cargo home of the run, which gives each store its sources. `sr import` writes the native manifests, and a
//! commit holds them. Then `sr update --precise` moves one locked package to its previous patch release, which gives a
//! second lock. `sr export` writes its `Cargo.lock`, and `cargo fetch` adds its archive. So a command reaches the
//! network only for a source that the cache lacks. An `sr` before `03b7b0d1` reads no such cache, so it fetches each
//! source.
//!
//! Each step is one event:
//!
//! - `edit`: one line at the end of a Rust source file: a function, a warning, a test that passes, a test that fails,
//!   or a compile error. A fix removes each failing test and each error of the soak from the files of one tree.
//! - `manifest`: a new empty feature in a member manifest.
//! - `lock`: the other lock of the setup in place of the lock of a tree.
//! - `checkout` and `rebase`: a commit of the work of a tree, then a checkout of the commit of another tree or of the
//!   import, or a rebase onto it. A rebase that stops on a conflict is aborted.
//! - `add` and `remove`: a new worktree at the commit of another tree, or the removal of a worktree but the first.
//! - `burst`: 1 to [`CLIENTS`] clients at once. Each one runs in a tree, which other clients can share: `sr check`,
//!   `sr build`, `sr test`, a build for CI (`CI=true`), or `sr store gc`. A client can get SIGINT or SIGKILL after a
//!   delay. After SIGINT it must end within [`STOP`]. A crash of a client, such as a panic, and a failed `sr store gc`
//!   stop the run ([`Ran::failed`]).
//!
//! The seed of the run and the index of a step choose its event ([`Rng`]). The choice reads the trees, and never the
//! result of a command. So `--until <step>` with the same seed and project replays a run up to that step.
//!
//! One burst in [`SAMPLE`] compares the clients of one tree and one command with a clean run: the same command in a new
//! worktree at the commit and the work of that tree (a binary diff of the tracked files), with an empty store. The comparison takes the
//! exit code, each diagnostic, each failed unit, the status of each test unit, the outcome of each case, and for a
//! build for CI the bytes of each final file ([`verdict`]). Of a Mach-O file it leaves out `LC_UUID` and the code
//! signature, which ld64 derives from the store paths of the debug map. After a difference, the record keeps both
//! outputs, and the run stops with its trees and its store.
//!
//! After each step, `sr store stats` gives the physical bytes of the store, its budget, and its working set (disk spec
//! 11.21). The machine admission service of the run gives its RSS, its descriptors, and its threads. The record
//! `soak-<date>/<seed>-<time>/steps.jsonl` under the user's qualification directory holds one line per step.
//! At the end, `sr store gc` runs,
//! and the store must hold at most its budget and 5% (disk promise 2). The run stops at the first of `--hours`,
//! `--until`, and a failure. With `--least <n>`, a run also fails when it made fewer than `n` comparisons, or when no
//! sweep took a store that was past its level back to it. A race of a build with the eviction shows only after that.

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use subrosa::{
    format::{
        json::{Writer, line},
        lock,
        toml::Datetime,
    },
    sys::process::{ProcessSpec, Status, found},
};

use crate::{
    bench, lab,
    oracle::Json,
    run::{self, named, read, write},
};

const USAGE: &str = "usage: cargo xtask soak --seed <n> --hours <h> [--until <step>] [--least <n>] [--sr <absolute path>] [--project <name>]";

/// The most hours of a run: two weeks, above the 7 days of the working-set qualification of 11.21.
const HOURS: f64 = 14.0 * 24.0;

/// The most worktrees at once, with the first one.
const TREES: usize = 6;

/// The most clients of one burst. This Mac has 10 cores, and the machine admission of `sr` shares them.
const CLIENTS: u64 = 8;

/// One burst in this many compares its clients with a clean run, which costs one cold command.
const SAMPLE: u64 = 4;

/// The shortest delay before the signal of a client, in milliseconds. A delay falls in one of three decades from it,
/// each with one chance in three: 10 to 100 ms, 100 ms to 1 s, or 1 to 10 s. A warm command of a corpus project takes
/// about 100 ms, and a cold one up to minutes, so a signal can come at each stage of both.
const DELAY: u64 = 10;

/// The bound from SIGINT to the end of a client: the stop timeout of a systemd unit (90 s), which a sweep of 37 GB
/// passed before `c4ceb609`.
const STOP: Duration = Duration::from_secs(90);

/// The interval of the checks of a client for its end, its signal, and its bound.
const POLL: Duration = Duration::from_millis(10);

/// The most packages that the setup tries for the second lock. Each try runs `sr update` once.
const TRIES: usize = 8;

/// The prefix of each line of an edit that a fix removes.
const BROKEN: [&str; 2] = ["compile_error!(\"soak ", "#[test] fn soak_fail_"];

/// The codes of the errors with which a command of a client can end with 1: a build with errors, and a test that failed.
/// The edits of the soak give both.
const FAILURES: [&str; 2] = ["SR5003", "SR5017"];

/// The number of SIGINT on Linux and macOS.
const SIGINT: i32 = 2;

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let usage = || USAGE.to_owned();
    let (mut seed, mut hours, mut until, mut least) = (None, None, None, None);
    let (mut sr, mut project) = (None, "ripgrep");
    for pair in args.chunks(2) {
        let [flag, value] = pair else { return Err(usage()) };
        match flag.as_str() {
            "--seed" => seed = Some(value.parse::<u64>().map_err(|_| usage())?),
            "--hours" => {
                let parsed = value
                    .parse::<f64>()
                    .ok()
                    .filter(|hours| *hours > 0.0 && *hours <= HOURS);
                hours = Some(parsed.ok_or_else(|| format!("--hours takes more than 0 and at most {HOURS}"))?);
            }
            "--until" => until = Some(value.parse::<u64>().map_err(|_| usage())?),
            "--least" => least = Some(value.parse::<u64>().map_err(|_| usage())?),
            "--sr" if Path::new(value).is_absolute() => sr = Some(PathBuf::from(value)),
            "--project" => project = value.as_str(),
            _ => return Err(usage()),
        }
    }
    let (Some(seed), Some(hours)) = (seed, hours) else {
        return Err(usage());
    };
    let options = Options {
        seed,
        limit: Duration::from_secs_f64(hours * 3600.0),
        until,
        least,
        sr,
        project,
    };
    soak(&options)
}

/// The options of a run.
struct Options<'a> {
    seed: u64,
    /// The time of the run, from `--hours`.
    limit: Duration,
    /// The last step, from `--until`.
    until: Option<u64>,
    /// The fewest comparisons of a run that counts, from `--least`.
    least: Option<u64>,
    /// The `sr` of `--sr`, else the release `sr` of this checkout.
    sr: Option<PathBuf>,
    project: &'a str,
}

fn soak(options: &Options<'_>) -> Result<(), String> {
    if cfg!(windows) {
        return Err("the soak runs on macOS and Linux, where a client can get SIGINT".to_owned());
    }
    let sr = match &options.sr {
        Some(sr) => sr.clone(),
        None => lab::release_sr()?,
    };
    let dir = bench::checkout(options.project)?;
    let channel = bench::project_toolchain(&dir)?;
    let cargo = lab::cargo_binary(&channel)?;
    let mut work = lab::scratch("soak")?;
    let env = Env {
        sr,
        store: work.join("store"),
        home: work.join("cargo-home"),
        compiler: lab::sr_toolchain(&cargo, &channel),
        admission: crate::scratch::admission().map_err(|error| error.to_string())?,
        work: work.to_path_buf(),
    };
    bench::trial_worktrees(&dir, 1, true, |trees| {
        let mut world = World::setup(&env, &dir, &trees[0], (&cargo, &channel))?;
        if options.until.is_some() {
            replayable(options, &world)?;
        }
        let mut record = Record::create(options, &env.sr, &world)?;
        let result = steps(options, &env, &mut world, &mut record);
        if result.is_ok() {
            world.close()?;
        }
        result
    })?;
    work.keep = false;
    Ok(())
}

/// Checks that the setup `world` of a replay (`--until`) gives the choices of the newest earlier run of its seed and its
/// project: [`World::choose`] reads whether a second lock exists, and the counts of the sources and the manifests. The
/// record of that run holds each of them. Another value would choose other events from the same seed, so the replay
/// stops. A seed with no earlier record has nothing to replay, and the run goes on.
fn replayable(options: &Options<'_>, world: &World) -> Result<(), String> {
    let evidence = record_root()?;
    let entries = |dir: &Path| -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        entries.flatten().map(|entry| entry.path()).collect()
    };
    let prefix = format!("{}-", options.seed);
    let mut runs: Vec<(PathBuf, Json)> = Vec::new();
    for day in entries(&evidence).into_iter().filter(|dir| {
        dir.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("soak-"))
    }) {
        for run in entries(&day).into_iter().filter(|dir| {
            dir.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(&prefix))
        }) {
            let steps = run.join("steps.jsonl");
            let Some(first) = fs::read_to_string(&steps)
                .ok()
                .and_then(|text| text.lines().next().map(str::to_owned))
            else {
                continue;
            };
            let line = Json::parse(&first).map_err(named(&steps))?;
            if line.get("project").text() == options.project {
                runs.push((run, line));
            }
        }
    }
    runs.sort_by(|(left, _), (right, _)| left.cmp(right));
    let Some((run, line)) = runs.last() else {
        eprintln!(
            "soak: no earlier record of seed {} of {}, so the replay checks no setup",
            options.seed, options.project
        );
        return Ok(());
    };
    let lock = world.locks.as_ref().map(|(_, change)| change.as_str());
    let recorded = (!line.get("lock").is_null()).then(|| line.get("lock").text());
    let counts = (line.get("sources").number(), line.get("manifests").number());
    if recorded != lock || counts != (world.sources.len() as u64, world.manifests.len() as u64) {
        return Err(format!(
            "the setup differs from that of the record {}: lock {recorded:?} and {counts:?} sources and manifests there, \
             lock {lock:?} and {} sources and {} manifests now, so the replay would choose other events",
            run.display(),
            world.sources.len(),
            world.manifests.len()
        ));
    }
    Ok(())
}

/// Runs the steps of `options`, and then the sweep and the check of disk promise 2.
fn steps(options: &Options<'_>, env: &Env, world: &mut World, record: &mut Record) -> Result<(), String> {
    let started = Instant::now();
    let (mut step, mut comparisons, mut evictions, mut held) = (0, 0, 0, 0);
    while started.elapsed() < options.limit && options.until.is_none_or(|until| step <= until) {
        let mut rng = Rng::new(options.seed, step);
        let seed = rng.0;
        let event = world.choose(&mut rng);
        let began = Instant::now();
        let ran = world.apply(env, step, &event)?;
        let (clients, sample) = match &event {
            Event::Burst { clients, sample } => (clients.as_slice(), *sample),
            _ => (&[][..], None),
        };
        // A failed step keeps the log of each client of its burst, which names the operation of each one.
        let mut logs: Vec<(String, PathBuf)> = (0..clients.len())
            .map(|index| (format!("client-{index}"), env.work.join(format!("client-{index}"))))
            .collect();
        let mut failed = None;
        for ((client, ran), (_, log)) in clients.iter().zip(&ran).zip(&logs) {
            if ran.failed(client, log)? {
                failed = Some((client, ran));
                break;
            }
        }
        if let Some((client, ran)) = failed {
            let failed = format!(
                "step {step}: `sr {}` in tree {} ended with {}",
                client.verb.name(),
                client.tree,
                ran.status
            );
            return Err(record.failure(&format!("failure-{step}"), &logs, failed));
        }
        let compared = compare(env, world, record, step, (clients, &ran), sample)?;
        let elapsed = began.elapsed();
        let store = stats(env, world).map_err(|error| {
            logs.push(("stats".to_owned(), env.work.join("stats")));
            record.failure(&format!("failure-{step}"), &logs, format!("step {step}: {error}"))
        })?;
        comparisons += u64::from(compared.is_some());
        // A sweep evicts until the store holds four fifths of its budget.
        let level = store.size / 5 * 4;
        evictions += u64::from(held > level && store.physical <= level);
        held = store.physical;
        let services = services(&env.admission.1)?;
        let described = event.describe(world);
        eprintln!(
            "step {step}, {described}: {:.1} s, store {} bytes",
            elapsed.as_secs_f64(),
            store.physical
        );
        record.line(|w| {
            w.key("type");
            w.string("step");
            w.key("step");
            w.u64(step);
            w.key("seed");
            w.string(&format!("{seed:016x}"));
            w.key("event");
            w.string(&described);
            w.key("trees");
            w.u64(world.trees.len() as u64);
            w.key("ms");
            w.u64(millis(elapsed));
            w.key("clients");
            w.array_start();
            for (client, ran) in clients.iter().zip(&ran) {
                w.object_start();
                client.write(w);
                ran.write(w);
                w.object_end();
            }
            w.array_end();
            w.key("compared");
            match &compared {
                Some(compared) => w.string(compared),
                None => w.null(),
            }
            store.write(w);
            w.key("services");
            w.array_start();
            for (process, [rss, descriptors, threads]) in &services {
                w.object_start();
                for (key, value) in [
                    ("process", u64::from(*process)),
                    ("rss", *rss),
                    ("descriptors", *descriptors),
                    ("threads", *threads),
                ] {
                    w.key(key);
                    w.u64(value);
                }
                w.object_end();
            }
            w.array_end();
        })?;
        step += 1;
    }
    // `sr store gc` waits for the sweep that a close started, so the stats follow it.
    let gc = env.work.join("gc");
    succeed(env.command(&world.trees[0], &env.store, Verb::Gc), &gc)
        .map_err(|error| record.failure("failure-end", &[("gc", &gc)], error))?;
    let stats_log = env.work.join("stats");
    let store = stats(env, world).map_err(|error| record.failure("failure-end", &[("stats", &stats_log)], error))?;
    record.line(|w| {
        w.key("type");
        w.string("end");
        for (key, value) in [("steps", step), ("comparisons", comparisons), ("evictions", evictions)] {
            w.key(key);
            w.u64(value);
        }
        store.write(w);
    })?;
    println!(
        "soak: {step} steps, {comparisons} comparisons and {evictions} evictions with no difference, store {} bytes after \
         the last sweep, budget {} bytes: {}",
        store.physical,
        store.size,
        record.dir.display()
    );
    if store.physical > store.size.saturating_add(store.size / 20) {
        return Err(format!(
            "disk promise 2 failed: the store holds {} bytes, past its budget of {} bytes and 5%",
            store.physical, store.size
        ));
    }
    match options.least {
        Some(least) if comparisons < least || evictions == 0 => Err(format!(
            "the run proves too little: it needs {least} comparisons and an eviction"
        )),
        _ => Ok(()),
    }
}

/// The `sr` of the run and what each of its commands shares.
struct Env {
    sr: PathBuf,
    store: PathBuf,
    /// The Cargo home of the run, whose archive cache the setup fills.
    home: PathBuf,
    /// The arguments that select the compiler of the project ([`lab::sr_toolchain`]).
    compiler: Vec<String>,
    /// The variable of the machine admission root, and the root of this checkout ([`crate::scratch::admission`]).
    admission: (&'static str, PathBuf),
    /// The directory of the run, for the store, the logs of the clients, and each clean run.
    work: PathBuf,
}

impl Env {
    /// The command `verb` of `sr` in `tree` with the store `store`.
    fn command(&self, tree: &Path, store: &Path, verb: Verb) -> Command {
        let mut command = self.sr(tree, store, verb.args());
        match verb {
            Verb::Ci => command.env("CI", "true"),
            _ => command.env_remove("CI"),
        };
        command
    }

    /// `sr <args>` in `tree` with the store `store`, the Cargo home, and the admission root of the run.
    fn sr(&self, tree: &Path, store: &Path, args: &[&str]) -> Command {
        let mut command = lab::sr_command(&self.sr, tree, (store, &self.compiler), args);
        command
            .env("CARGO_HOME", &self.home)
            .env(self.admission.0, &self.admission.1);
        command
    }
}

/// The trees of the run, and what the events of the seed changed in them.
struct World {
    /// The checkout of the corpus project, whose repository holds each worktree.
    dir: PathBuf,
    /// The directory of the worktrees.
    parent: PathBuf,
    /// The commit of the import.
    base: String,
    /// Each worktree. The first one stays for the whole run.
    trees: Vec<PathBuf>,
    /// The count of the worktrees made so far, which names the next one.
    made: usize,
    /// Each Rust source file of the project, from its root, but the files of `fuzz/`.
    sources: Vec<String>,
    /// Each member manifest with a `[features]` table, from the root, but the manifests of `fuzz/`.
    manifests: Vec<String>,
    /// The lock of the import, the lock of `sr update --precise`, and the change between them.
    locks: Option<([Vec<u8>; 2], String)>,
    /// Each source, by its index, to which an edit gave a failing test or a compile error.
    broken: BTreeSet<usize>,
    /// The clean worktree and the store of the last comparison, which go at the next one.
    clean: Option<(PathBuf, PathBuf)>,
}

impl World {
    /// Prepares the first worktree `tree` of `dir` ([module docs](self)). `cargo` is the Cargo of the toolchain of the
    /// project.
    fn setup(env: &Env, dir: &Path, tree: &Path, (cargo, channel): (&Path, &str)) -> Result<Self, String> {
        let fetch = || {
            let fetch = lab::cargo_command(cargo, channel, tree, &env.home, &["fetch", "--locked", "--quiet"]);
            succeed(fetch, &env.work.join("fetch"))
        };
        fetch()?;
        succeed(env.sr(tree, &env.store, &["import"]), &env.work.join("import"))?;
        git(tree, ["add", "-A"])?;
        git(tree, ["commit", "-qm", "Import the project into subrosa"])?;
        let base = git(tree, ["rev-parse", "HEAD"])?;
        let listed = |pattern: &str| -> Result<Vec<String>, String> {
            let files = git(tree, ["ls-files", "-z", "--", pattern])?;
            Ok((files.split('\0'))
                .filter(|file| !file.is_empty() && !file.starts_with("fuzz/"))
                .map(str::to_owned)
                .collect())
        };
        let sources = listed("*.rs")?;
        let mut manifests = listed("*subrosa.toml")?;
        manifests.retain(|file| fs::read_to_string(tree.join(file)).is_ok_and(|text| text.contains("\n[features]\n")));
        let path = tree.join("subrosa.lock");
        let first = fs::read(&path).map_err(named(&path))?;
        let lock::Read::One(parsed) =
            lock::read(&first).map_err(|error| format!("{}: {}", path.display(), error.message))?
        else {
            return Err(format!("{}: a lock with merge conflicts", path.display()));
        };
        // A package of crates.io with one record and a patch release past 0, whose previous patch release the
        // requirements of the project can take.
        let names: Vec<&str> = (parsed.packages.iter())
            .filter_map(|package| package.identity.split(' ').next())
            .collect();
        let candidates = (parsed.packages.iter()).filter(|package| {
            let name = package.identity.split(' ').next().unwrap_or_default();
            !package.identity.contains(" (")
                && package.version.patch > 0
                && package.version.pre.is_empty()
                && names.iter().filter(|other| **other == name).count() == 1
        });
        let mut locks = None;
        for package in candidates.take(TRIES) {
            let name = package.identity.split(' ').next().unwrap_or_default();
            let version = &package.version;
            let precise = format!("{}.{}.{}", version.major, version.minor, version.patch - 1);
            let update = env.sr(tree, &env.store, &["update", name, "--precise", &precise]);
            if succeed(update, &env.work.join("update")).is_ok()
                && let Ok(second) = fs::read(&path)
                && second != first
            {
                succeed(env.sr(tree, &env.store, &["export"]), &env.work.join("export"))?;
                fetch()?;
                locks = Some(([first, second], format!("{name} {version} to {precise}")));
                break;
            }
            // A failed try leaves no change for the next one.
            git(tree, ["reset", "-q", "--hard", "HEAD"])?;
        }
        git(tree, ["reset", "-q", "--hard", "HEAD"])?;
        Ok(Self {
            dir: dir.to_path_buf(),
            parent: tree.parent().ok_or("a worktree has no parent")?.to_path_buf(),
            base,
            trees: vec![tree.to_path_buf()],
            made: 1,
            sources,
            manifests,
            locks,
            broken: BTreeSet::new(),
            clean: None,
        })
    }

    /// The event of a step: each choice comes from `rng` and the trees.
    fn choose(&self, rng: &mut Rng) -> Event {
        let trees = self.trees.len();
        let tree = rng.index(trees);
        let kinds = [
            (if self.sources.is_empty() { 0 } else { 30 }, "edit"),
            (if self.manifests.is_empty() { 0 } else { 4 }, "manifest"),
            (if self.locks.is_none() { 0 } else { 4 }, "lock"),
            (5, "checkout"),
            (5, "rebase"),
            (if trees < TREES { 4 } else { 0 }, "add"),
            (if trees > 1 { 3 } else { 0 }, "remove"),
            (45, "burst"),
        ];
        match rng.pick(&kinds) {
            "edit" => {
                let edits = [
                    (4, Edit::Function),
                    (2, Edit::Warning),
                    (2, Edit::Pass),
                    (1, Edit::Fail),
                    (1, Edit::Error),
                    (if self.broken.is_empty() { 0 } else { 3 }, Edit::Fix),
                ];
                let edit = rng.pick(&edits);
                Event::Edit {
                    tree,
                    file: rng.index(self.sources.len()),
                    edit,
                }
            }
            "manifest" => Event::Manifest {
                tree,
                file: rng.index(self.manifests.len()),
            },
            "lock" => Event::Lock { tree },
            "checkout" => Event::Checkout {
                tree,
                to: rng.index(trees + 1),
            },
            "rebase" => Event::Rebase {
                tree,
                onto: rng.index(trees + 1),
            },
            "add" => Event::Add { from: tree },
            "remove" => Event::Remove {
                tree: 1 + rng.index(trees - 1),
            },
            _ => {
                let count = 1 + rng.below(CLIENTS);
                let verbs = [
                    (3, Verb::Check),
                    (3, Verb::Build),
                    (3, Verb::Test),
                    (1, Verb::Ci),
                    (1, Verb::Gc),
                ];
                let clients: Vec<Client> = (0..count)
                    .map(|_| {
                        let (tree, verb) = (rng.index(trees), rng.pick(&verbs));
                        let decade = DELAY * 10u64.pow(u32::try_from(rng.below(3)).unwrap_or_default());
                        let delay = Duration::from_millis(decade + rng.below(9 * decade));
                        let fates = [(17, Fate::End), (2, Fate::Interrupt(delay)), (1, Fate::Kill(delay))];
                        Client {
                            tree,
                            verb,
                            fate: rng.pick(&fates),
                        }
                    })
                    .collect();
                let comparable = comparable(&clients);
                let sample =
                    (rng.below(SAMPLE) == 0 && !comparable.is_empty()).then(|| comparable[rng.index(comparable.len())]);
                Event::Burst { clients, sample }
            }
        }
    }

    /// Applies `event` of the step `step`, and gives how each client of a burst ended.
    fn apply(&mut self, env: &Env, step: u64, event: &Event) -> Result<Vec<Ran>, String> {
        let head = |world: &Self, index: usize| match world.trees.get(index) {
            Some(tree) => git(tree, ["rev-parse", "HEAD"]),
            None => Ok(world.base.clone()),
        };
        let commit = |tree: &Path| {
            git(
                tree,
                ["commit", "-qa", "--allow-empty", "-m", &format!("Soak step {step}")],
            )
        };
        match *event {
            Event::Edit { tree, file, edit } => {
                let tree = &self.trees[tree];
                if edit == Edit::Fix {
                    for &broken in &self.broken {
                        let path = tree.join(&self.sources[broken]);
                        let text = read(&path)?;
                        let kept: String = (text.split_inclusive('\n'))
                            .filter(|line| !BROKEN.iter().any(|prefix| line.starts_with(prefix)))
                            .collect();
                        if kept != text {
                            write(&path, &kept)?;
                        }
                    }
                    return Ok(Vec::new());
                }
                let path = tree.join(&self.sources[file]);
                let line = match edit {
                    Edit::Function => format!("#[allow(dead_code)] fn soak_{step}() -> u64 {{ {step} }}"),
                    Edit::Warning => format!("#[warn(unused_variables)] const _: () = {{ let soak_{step} = (); }};"),
                    Edit::Pass => format!("#[test] fn soak_pass_{step}() {{}}"),
                    Edit::Fail => format!("{}{step}() {{ panic!(\"soak {step}\"); }}", BROKEN[1]),
                    Edit::Error | Edit::Fix => format!("{}{step}\");", BROKEN[0]),
                };
                if matches!(edit, Edit::Fail | Edit::Error) {
                    self.broken.insert(file);
                }
                write(&path, format!("{}\n{line}\n", read(&path)?))?;
            }
            Event::Manifest { tree, file } => {
                let path = self.trees[tree].join(&self.manifests[file]);
                let text = read(&path)?;
                write(
                    &path,
                    text.replacen("\n[features]\n", &format!("\n[features]\nsoak-{step} = []\n"), 1),
                )?;
            }
            Event::Lock { tree } => {
                let Some(([first, second], _)) = &self.locks else {
                    return Ok(Vec::new());
                };
                let path = self.trees[tree].join("subrosa.lock");
                let next = if fs::read(&path).is_ok_and(|current| current == *second) {
                    first
                } else {
                    second
                };
                write(&path, next)?;
            }
            Event::Checkout { tree, to } => {
                let target = head(self, to)?;
                commit(&self.trees[tree])?;
                git(&self.trees[tree], ["checkout", "-q", "--detach", &target])?;
            }
            Event::Rebase { tree, onto } => {
                let target = head(self, onto)?;
                let tree = &self.trees[tree];
                commit(tree)?;
                if git(tree, ["rebase", "-q", "-X", "theirs", &target]).is_err() {
                    git(tree, ["rebase", "--abort"])?;
                }
            }
            Event::Add { from } => {
                let target = head(self, from)?;
                let tree = self.parent.join(self.made.to_string());
                add_tree(&self.dir, &tree, &target)?;
                self.trees.push(tree);
                self.made += 1;
            }
            Event::Remove { tree } => {
                let tree = self.trees.remove(tree);
                self.remove(&tree)?;
            }
            Event::Burst { ref clients, .. } => {
                return thread::scope(|scope| {
                    let runs: Vec<_> = (clients.iter().enumerate())
                        .map(|(index, chosen)| {
                            let command = env.command(&self.trees[chosen.tree], &env.store, chosen.verb);
                            let log = env.work.join(format!("client-{index}"));
                            scope.spawn(move || client(command, chosen.fate, &log))
                        })
                        .collect();
                    (runs.into_iter())
                        .map(|run| run.join().map_err(|_| "a client panicked".to_owned())?)
                        .collect()
                });
            }
        }
        Ok(Vec::new())
    }

    /// Removes the worktree `tree`. The store can protect its `target/`, so that goes first.
    fn remove(&self, tree: &Path) -> Result<(), String> {
        lab::remove_tree(&tree.join("target"))?;
        let remove = [
            OsStr::new("worktree"),
            "remove".as_ref(),
            "--force".as_ref(),
            tree.as_os_str(),
        ];
        git(&self.dir, remove).map(drop)
    }

    /// Removes the clean worktree and the clean store of the last comparison. Its flush is over by the next one.
    fn discard_clean(&mut self) -> Result<(), String> {
        if let Some((tree, store)) = self.clean.take() {
            self.remove(&tree)?;
            lab::remove_tree(&store)?;
        }
        Ok(())
    }

    /// Removes each worktree that the run made, and the `target/` of the first one, which the lab removes.
    fn close(&mut self) -> Result<(), String> {
        self.discard_clean()?;
        for tree in self.trees.split_off(1) {
            self.remove(&tree)?;
        }
        lab::remove_tree(&self.trees[0].join("target"))
    }
}

/// The place of each client of `clients` that a clean run can check: each one that runs to its end and is no
/// `sr store gc`. A build for CI compares the bytes of the final files of its tree after the burst. `sr build` and
/// `sr test` write other bytes to the same paths, so a build for CI with such a client in its tree is no sample.
fn comparable(clients: &[Client]) -> Vec<usize> {
    let placed = |client: &Client| {
        (clients.iter()).any(|other| other.tree == client.tree && matches!(other.verb, Verb::Build | Verb::Test))
    };
    (clients.iter().enumerate())
        .filter(|(_, client)| client.verb != Verb::Gc && matches!(client.fate, Fate::End))
        .filter(|(_, client)| client.verb != Verb::Ci || !placed(client))
        .map(|(index, _)| index)
        .collect()
}

/// Compares the clients of one tree and one command of a burst with a clean run, when the burst is a sample. Gives the
/// tree and the command.
fn compare(
    env: &Env,
    world: &mut World,
    record: &Record,
    step: u64,
    (clients, ran): (&[Client], &[Ran]),
    sample: Option<usize>,
) -> Result<Option<String>, String> {
    let Some(sample) = sample else { return Ok(None) };
    let Client { tree, verb, .. } = clients[sample];
    world.discard_clean()?;
    let soaked = &world.trees[tree];
    let head = git(soaked, ["rev-parse", "HEAD"])?;
    let (clean, store) = (world.parent.join("clean"), env.work.join(format!("clean-{step}")));
    add_tree(&world.dir, &clean, &head)?;
    world.clean = Some((clean.clone(), store.clone()));
    copy_work(soaked, &clean, &env.work.join("tracked.patch"))
        .map_err(|error| format!("step {step}: could not copy tree {tree} for the clean comparison: {error}"))?;
    let log = env.work.join("clean");
    let reference = client(env.command(&clean, &store, verb), Fate::End, &log)?;
    let expected = verdict(verb, &reference, &log, (&clean, &store))?;
    for (index, (chosen, ran)) in clients.iter().zip(ran).enumerate() {
        if chosen.tree != tree || chosen.verb != verb || !matches!(chosen.fate, Fate::End) {
            continue;
        }
        let soaked_log = env.work.join(format!("client-{index}"));
        let found = verdict(verb, ran, &soaked_log, (soaked, &env.store))?;
        if found != expected {
            let kept = record.keep(
                &format!("difference-{step}"),
                &[("soaked", &soaked_log), ("clean", &log)],
            )?;
            for (name, lines) in [("soaked", &found), ("clean", &expected)] {
                write(kept.join(name).with_extension("verdict"), &(lines.join("\n") + "\n"))?;
            }
            let only = |of: &[String], other: &[String]| -> Vec<String> {
                of.iter()
                    .filter(|line| !other.contains(line))
                    .take(10)
                    .cloned()
                    .collect()
            };
            return Err(format!(
                "step {step}: `{}` in tree {tree} differs from a clean run.\nonly soaked: {:?}\nonly clean: {:?}\n\
                 both outputs: {}\nsoaked tree: {}\nclean tree: {}",
                verb.name(),
                only(&found, &expected),
                only(&expected, &found),
                kept.display(),
                soaked.display(),
                clean.display()
            ));
        }
    }
    Ok(Some(format!("tree {tree} {}", verb.name())))
}

/// The verdict of a client of `verb`, whose standard output is `<log>.out`: its exit code, then one sorted line for
/// each diagnostic, each failed unit, each test unit and its status, each case and its outcome, and for a build for CI
/// each final file and the digest of its bytes. `<root>` and `<store>` stand for the paths of its tree and its store.
fn verdict(verb: Verb, ran: &Ran, log: &Path, (tree, store): (&Path, &Path)) -> Result<Vec<String>, String> {
    let out = read(log.with_extension("out"))?;
    let mut spellings = Vec::new();
    for (path, name) in [(tree, "<root>"), (store, "<store>")] {
        spellings.push((path.display().to_string(), name));
        if let Ok(real) = fs::canonicalize(path) {
            spellings.push((real.display().to_string(), name));
        }
    }
    // A longer spelling goes first, so no shorter one cuts it.
    spellings.sort_by_key(|(spelling, _)| std::cmp::Reverse(spelling.len()));
    let local = |text: &str| {
        (spellings.iter()).fold(text.to_owned(), |text, (spelling, name)| {
            text.replace(spelling.as_str(), name)
        })
    };
    let mut lines = Vec::new();
    for row in out.lines().map(Json::parse) {
        let row = row?;
        let unit = |row: &Json| {
            format!(
                "{} {} {}",
                row.get("package").text(),
                row.get("crate").text(),
                row.get("kind").text()
            )
        };
        match row.get("type").text() {
            "diagnostic" => {
                let message = row.get("message");
                let text = match message.get("rendered").text() {
                    "" => format!("{} {}", row.get("code").text(), row.get("message").text()),
                    rendered => rendered.to_owned(),
                };
                lines.push(format!("diagnostic {}", local(&text)));
            }
            "build" => lines.extend((row.get("failed").items().iter()).map(|name| format!("failed {}", name.text()))),
            "test" => lines.push(format!("test {} {}", unit(&row), row.get("status").text())),
            "case" => lines.push(format!(
                "case {} {} {}",
                unit(&row),
                row.get("name").text(),
                row.get("outcome").text()
            )),
            "artifact" if verb == Verb::Ci => {
                for (path, digest) in digests(&tree.join(row.get("path").text()))? {
                    lines.push(format!("file {} {digest}", local(&path.display().to_string())));
                }
            }
            _ => {}
        }
    }
    lines.sort();
    lines.insert(0, format!("exit {:?}", ran.status.code()));
    Ok(lines)
}

/// What `sr store stats` gives of the store.
struct Store {
    physical: u64,
    /// The budget.
    size: u64,
    working: u64,
    free: u64,
    /// The bytes of batches that wait for operations that run.
    waiting: u64,
}

impl Store {
    fn write(&self, w: &mut Writer) {
        w.key("store");
        w.object_start();
        for (key, value) in [
            ("physical", self.physical),
            ("size", self.size),
            ("working", self.working),
            ("free", self.free),
            ("waiting", self.waiting),
        ] {
            w.key(key);
            w.u64(value);
        }
        w.object_end();
    }
}

/// The store line of `sr store stats` in the first tree.
fn stats(env: &Env, world: &World) -> Result<Store, String> {
    let log = env.work.join("stats");
    let command = env.sr(&world.trees[0], &env.store, &["--format", "json", "store", "stats"]);
    if !client(command, Fate::End, &log)?.status.success() {
        return Err(format!(
            "`sr store stats` failed: {}",
            log.with_extension("err").display()
        ));
    }
    for row in read(log.with_extension("out"))?.lines().map(Json::parse) {
        let row = row?;
        if row.get("type").text() == "store" {
            let field = |key| row.get(key).number();
            return Ok(Store {
                physical: field("physical"),
                size: field("size"),
                working: field("working"),
                free: field("free"),
                waiting: field("waiting"),
            });
        }
    }
    Err(format!(
        "`sr store stats` gave no store line: {}",
        log.with_extension("out").display()
    ))
}

/// The RSS in bytes, the open descriptors, and the threads of each machine admission service of the root `root`, by
/// its process ID. A service that ends meanwhile gives none.
fn services(root: &Path) -> Result<Vec<(u32, [u64; 3])>, String> {
    let services = crate::scratch::admission_services().map_err(|error| error.to_string())?;
    Ok((services.into_iter())
        .filter(|(_, of)| of == root)
        .filter_map(|(process, _)| Some((process, usage(process)?)))
        .collect())
}

/// The RSS in bytes, the open descriptors, and the threads of the process `process`.
#[cfg(target_os = "linux")]
fn usage(process: u32) -> Option<[u64; 3]> {
    let status = fs::read_to_string(format!("/proc/{process}/status")).ok()?;
    let field = |name: &str| -> Option<u64> {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let descriptors = fs::read_dir(format!("/proc/{process}/fd")).ok()?.count();
    Some([
        field("VmRSS:")?.saturating_mul(1024),
        u64::try_from(descriptors).ok()?,
        field("Threads:")?,
    ])
}

/// The RSS in bytes, the open descriptors, and the threads of the process `process`: `ps` gives the RSS in KiB and a
/// line for each thread after its header, and `lsof` a line `f<number>` for each descriptor.
#[cfg(not(target_os = "linux"))]
fn usage(process: u32) -> Option<[u64; 3]> {
    let process = process.to_string();
    let listed = |program: &str, args: &[&str]| output(Command::new(program).args(args).arg(&process), PROBE).ok();
    let rss: u64 = listed("ps", &["-o", "rss=", "-p"])?.parse().ok()?;
    let threads = listed("ps", &["-M", "-p"])?.lines().count().checked_sub(1)?;
    let files = listed("lsof", &["-n", "-P", "-F", "f", "-p"])?;
    let descriptors = (files.lines())
        .filter(|line| {
            line.strip_prefix('f')
                .is_some_and(|fd| fd.bytes().all(|byte| byte.is_ascii_digit()))
        })
        .count();
    Some([
        rss.saturating_mul(1024),
        u64::try_from(descriptors).ok()?,
        u64::try_from(threads).ok()?,
    ])
}

/// The record of a run: one JSON line for the setup, one for each step, and one for the end.
struct Record {
    dir: PathBuf,
    steps: fs::File,
    writer: Writer,
}

/// The directory that holds both new records and the records that a replay reads.
fn record_root() -> Result<PathBuf, String> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/state")))
        .ok_or("cannot locate the user state directory for soak records")?;
    Ok(state.join("subrosa/qualification"))
}

impl Record {
    /// Makes the record directory and writes the first line with the setup `world`.
    fn create(options: &Options<'_>, sr: &Path, world: &World) -> Result<Self, String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?;
        let now = Datetime::utc(i64::try_from(now.as_secs()).map_err(|error| error.to_string())?);
        let (Some(date), Some(time)) = (now.date, now.time) else {
            return Err("the clock gives no date".to_owned());
        };
        let dir = record_root()?.join(format!(
            "soak-{:04}{:02}{:02}/{}-{:02}{:02}{:02}",
            date.year, date.month, date.day, options.seed, time.hour, time.minute, time.second
        ));
        fs::create_dir_all(&dir).map_err(named(&dir))?;
        let path = dir.join("steps.jsonl");
        let steps = fs::File::create_new(&path).map_err(named(&path))?;
        eprintln!("soak record: {}", dir.display());
        let digest = digest(sr, true)?;
        let mut record = Self {
            dir,
            steps,
            writer: Writer::new(),
        };
        record.line(|w| {
            w.key("type");
            w.string("run");
            w.key("time");
            w.string(&now.to_string());
            w.key("seed");
            w.u64(options.seed);
            w.key("project");
            w.string(options.project);
            w.key("sr");
            w.string(&sr.display().to_string());
            w.key("digest");
            w.string(&digest);
            w.key("host");
            w.string(&format!("{} {}", std::env::consts::OS, std::env::consts::ARCH));
            w.key("base");
            w.string(&world.base);
            w.key("sources");
            w.u64(world.sources.len() as u64);
            w.key("manifests");
            w.u64(world.manifests.len() as u64);
            w.key("lock");
            match &world.locks {
                Some((_, change)) => w.string(change),
                None => w.null(),
            }
        })?;
        Ok(record)
    }

    /// Copies `<log>.out` and `<log>.err` of each log into `<name>/<label>.out` and `<name>/<label>.err` of the record,
    /// and gives that directory.
    fn keep(&self, name: &str, logs: &[(impl AsRef<str>, impl AsRef<Path>)]) -> Result<PathBuf, String> {
        let kept = self.dir.join(name);
        fs::create_dir_all(&kept).map_err(named(&kept))?;
        for (label, log) in logs {
            for extension in ["out", "err"] {
                let from = log.as_ref().with_extension(extension);
                fs::copy(&from, kept.join(label.as_ref()).with_extension(extension)).map_err(named(&from))?;
            }
        }
        Ok(kept)
    }

    /// Keeps the logs of a failed step in `<name>/` of the record ([`Record::keep`]), and gives `error` with that
    /// directory.
    fn failure(&self, name: &str, logs: &[(impl AsRef<str>, impl AsRef<Path>)], error: String) -> String {
        match self.keep(name, logs) {
            Ok(kept) => format!("{error}\nlogs: {}", kept.display()),
            Err(keep) => format!("{error}\n{keep}"),
        }
    }

    fn line(&mut self, fill: impl FnOnce(&mut Writer)) -> Result<(), String> {
        line(&mut self.steps, &mut self.writer, fill).map_err(named(&self.dir))
    }
}

/// The event of one step ([module docs](self)). Each tree is an index of [`World::trees`], and the index past the
/// last tree names the commit of the import.
enum Event {
    Edit {
        tree: usize,
        file: usize,
        edit: Edit,
    },
    Manifest {
        tree: usize,
        file: usize,
    },
    Lock {
        tree: usize,
    },
    Checkout {
        tree: usize,
        to: usize,
    },
    Rebase {
        tree: usize,
        onto: usize,
    },
    Add {
        from: usize,
    },
    Remove {
        tree: usize,
    },
    /// The clients, and the client whose tree and command a clean run checks.
    Burst {
        clients: Vec<Client>,
        sample: Option<usize>,
    },
}

impl Event {
    /// The event with its trees and files, after [`World::apply`].
    fn describe(&self, world: &World) -> String {
        let commit = |index: usize| match index < world.trees.len() {
            true => format!("tree {index}"),
            false => "the import".to_owned(),
        };
        match self {
            Self::Edit { tree, file, edit } => format!("edit tree {tree} {} {edit:?}", world.sources[*file]),
            Self::Manifest { tree, file } => format!("manifest tree {tree} {}", world.manifests[*file]),
            Self::Lock { tree } => format!("lock tree {tree}"),
            Self::Checkout { tree, to } => format!("checkout tree {tree} to {}", commit(*to)),
            Self::Rebase { tree, onto } => format!("rebase tree {tree} onto {}", commit(*onto)),
            Self::Add { from } => format!("add a tree from {}", commit(*from)),
            Self::Remove { tree } => format!("remove tree {tree}"),
            Self::Burst { clients, .. } => format!("burst of {}", clients.len()),
        }
    }
}

/// The kind of an edit of a source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    Function,
    Warning,
    Pass,
    Fail,
    Error,
    Fix,
}

/// The command of a client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verb {
    Check,
    Build,
    Test,
    /// `sr build` for CI.
    Ci,
    Gc,
}

impl Verb {
    const fn name(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Build => "build",
            Self::Test => "test",
            Self::Ci => "build for CI",
            Self::Gc => "store gc",
        }
    }

    const fn args(self) -> &'static [&'static str] {
        match self {
            Self::Check => &["--format", "json", "check", "--workspace", "--locked"],
            Self::Build | Self::Ci => &["--format", "json", "build", "--workspace", "--locked"],
            Self::Test => &["--format", "json", "test", "--workspace", "--locked"],
            Self::Gc => &["store", "gc"],
        }
    }
}

/// What happens to a client: it runs to its end, or it gets SIGINT or SIGKILL after its delay.
#[derive(Clone, Copy, Debug)]
enum Fate {
    End,
    Interrupt(Duration),
    Kill(Duration),
}

/// One client of a burst.
struct Client {
    tree: usize,
    verb: Verb,
    fate: Fate,
}

impl Client {
    fn write(&self, w: &mut Writer) {
        w.key("tree");
        w.u64(self.tree as u64);
        w.key("command");
        w.string(self.verb.name());
        w.key("fate");
        w.string(match self.fate {
            Fate::End => "end",
            Fate::Interrupt(_) => "SIGINT",
            Fate::Kill(_) => "SIGKILL",
        });
        if let Fate::Interrupt(delay) | Fate::Kill(delay) = self.fate {
            w.key("delay_ms");
            w.u64(millis(delay));
        }
    }
}

/// How a client ended.
struct Ran {
    status: ExitStatus,
    elapsed: Duration,
    /// Whether its signal came before its end.
    signaled: bool,
}

impl Ran {
    /// Whether `client`, whose standard output is `<log>.out`, failed as no command of `sr` may: a crash, such as a
    /// panic (101) or an abort, a failed `sr store gc`, or an end with 1 for an error with a code that is no failure of
    /// a build or a test ([`FAILURES`]). A command ends with 0 or 1. After its SIGINT it can also end with 130 or by
    /// SIGINT, and after its SIGKILL in each way.
    fn failed(&self, client: &Client, log: &Path) -> Result<bool, String> {
        Ok(match (client.fate, self.status.code()) {
            (Fate::End, Some(0)) | (Fate::Interrupt(_) | Fate::Kill(_), Some(0 | 1)) => false,
            (Fate::End, Some(1)) => client.verb == Verb::Gc || unexpected(log)?,
            (Fate::Interrupt(_), Some(130)) | (Fate::Kill(_), _) => !self.signaled,
            (Fate::Interrupt(_), None) => !self.signaled || signal(self.status) != Some(SIGINT),
            _ => true,
        })
    }

    fn write(&self, w: &mut Writer) {
        w.key("exit");
        match self.status.code() {
            Some(code) => w.i64(i64::from(code)),
            None => w.null(),
        }
        w.key("signaled");
        w.bool(self.signaled);
        w.key("ms");
        w.u64(millis(self.elapsed));
    }
}

/// Accept a named failure only when a test inserted by the soak panicked and the test summary reports failure.
fn unexpected(log: &Path) -> Result<bool, String> {
    let mut failed_cases = Vec::new();
    let mut reported = Vec::new();
    let mut summary = false;
    for row in read(log.with_extension("out"))?.lines().map(Json::parse) {
        let row = row?;
        let name = row.get("name").text();
        if row.get("type").text() == "case"
            && row.get("outcome").text() == "failed"
            && row.get("status").text() == "exit 101"
            && name
                .rsplit("::")
                .next()
                .and_then(|item| item.strip_prefix("soak_fail_"))
                .is_some_and(|step| step.parse::<u64>().is_ok())
        {
            failed_cases.push(name.to_owned());
        }
        if row.get("type").text() != "diagnostic" || row.get("severity").text() != "error" {
            continue;
        }
        let code = row.get("code").text();
        if code == "SR5077" {
            let Some((name, _)) = row
                .get("message")
                .text()
                .strip_prefix('`')
                .and_then(|msg| msg.split_once('`'))
            else {
                return Ok(true);
            };
            reported.push(name.to_owned());
        } else if code.starts_with("SR") && !FAILURES.contains(&code) {
            return Ok(true);
        }
        summary |= code == "SR5017";
    }
    Ok(!reported.is_empty() && (!summary || reported.iter().any(|name| !failed_cases.contains(name))))
}

/// The signal that ended a process with the status `status`, when one did.
#[cfg(unix)]
fn signal(status: ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(&status)
}

/// No signal ends a process on Windows, where the soak does not run.
#[cfg(not(unix))]
const fn signal(_: ExitStatus) -> Option<i32> {
    None
}

/// Runs `command` with its standard output in `<log>.out` and its standard error in `<log>.err`, and gives `fate` to
/// it: its SIGINT or its SIGKILL goes to its own process alone. A client ends within [`lab::BUILD`], and within [`STOP`]
/// of its SIGINT. Else its tree ends ([`end_tree`]), and the run stops. The client leads a process group of its own, so
/// the end of its tree reaches no process of the harness.
fn client(mut command: Command, fate: Fate, log: &Path) -> Result<Ran, String> {
    let file = |extension: &str| {
        let path = log.with_extension(extension);
        fs::File::create(&path).map_err(named(&path))
    };
    command.stdin(Stdio::null()).stdout(file("out")?).stderr(file("err")?);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let started = Instant::now();
    let mut child = command.spawn().map_err(named(&log))?;
    let mut signaled = None;
    loop {
        if let Some(status) = child.try_wait().map_err(named(&log))? {
            return Ok(Ran {
                status,
                elapsed: started.elapsed(),
                signaled: signaled.is_some(),
            });
        }
        let elapsed = started.elapsed();
        match fate {
            Fate::Interrupt(delay) if signaled.is_none() && elapsed >= delay => {
                // A client that ended meanwhile needs no signal, so the result of `kill` counts for nothing.
                drop(Command::new("kill").args(["-INT", &child.id().to_string()]).output());
                signaled = Some(elapsed);
            }
            Fate::Kill(delay) if signaled.is_none() && elapsed >= delay => {
                // The same: a client that ended meanwhile needs no kill.
                drop(child.kill());
                signaled = Some(elapsed);
            }
            _ => {}
        }
        let bound = signaled.map_or(lab::BUILD, |at| at + STOP);
        if elapsed > bound {
            let ended = end_tree(child.id());
            // The run stops with this error, and a process that the end missed shows in the next one, so the result of
            // the wait counts for nothing.
            drop(child.wait());
            return Err(format!(
                "{} ran {:.0} s, past its bound of {} s: {}{}",
                command.get_program().display(),
                elapsed.as_secs_f64(),
                bound.as_secs(),
                log.display(),
                ended
                    .err()
                    .map(|error| format!("\nits tree did not end: {error}"))
                    .unwrap_or_default()
            ));
        }
        thread::sleep(POLL);
    }
}

/// The B3 digest of the bytes of the file at `path`. With `identity` false, it leaves out the `LC_UUID` and the code
/// signature of a Mach-O file, which ld64 derives from the store paths of the debug map
/// ([`crate::macho::without_identity`]).
fn digest(path: &Path, identity: bool) -> Result<String, String> {
    let bytes = fs::read(path).map_err(named(&path))?;
    let digest = match identity {
        true => subrosa::digest::B3::of(&bytes),
        false => subrosa::digest::B3::of(&crate::macho::without_identity(&bytes)),
    };
    Ok(digest.to_string())
}

/// The most files below a final file that is a directory, such as the debug bundle `rg.dSYM` of macOS, which holds 3.
const BUNDLE: usize = 1024;

/// The digest of the final file `path` ([`digest`] with no identity), or of each file below it, in the order of their
/// paths, when it is a directory. The relocation map of a debug bundle of macOS names its binary by its path in the
/// store: its line `binary-path` counts with no value.
fn digests(path: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    if !fs::symlink_metadata(path).map_err(named(path))?.is_dir() {
        return Ok(vec![(path.to_path_buf(), digest(path, false)?)]);
    }
    let (mut dirs, mut files) = (vec![path.to_path_buf()], Vec::new());
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).map_err(named(&dir))? {
            let entry = entry.map_err(named(&dir))?.path();
            match fs::symlink_metadata(&entry).map_err(named(&entry))?.is_dir() {
                true => dirs.push(entry),
                false => files.push(entry),
            }
        }
        if files.len() + dirs.len() > BUNDLE {
            return Err(format!("{} holds more than {BUNDLE} files", path.display()));
        }
    }
    files.sort();
    (files.into_iter())
        .map(|file| {
            let bytes = fs::read(&file).map_err(named(&file))?;
            let bytes = match file.extension().is_some_and(|extension| extension == "yml") {
                true => String::from_utf8_lossy(&bytes)
                    .lines()
                    .map(|line| {
                        if line.trim_start().starts_with("binary-path:") {
                            "binary-path:"
                        } else {
                            line
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into_bytes(),
                false => crate::macho::without_identity(&bytes),
            };
            Ok((file, subrosa::digest::B3::of(&bytes).to_string()))
        })
        .collect()
}

/// Kills the tree of the client whose process `leader` leads its process group: each descendant of `leader` by its
/// parent, then the group. A child that `sr` starts leads a session of its own, so the kill of the group alone misses
/// it. A process that ends meanwhile needs no kill.
#[cfg(unix)]
fn end_tree(leader: u32) -> Result<(), String> {
    let table = output(Command::new("ps").args(["-A", "-o", "pid=,ppid="]), PROBE)?;
    let parents: Vec<(u32, u32)> = (table.lines())
        .filter_map(|line| {
            let mut fields = line.split_whitespace().map(str::parse::<u32>);
            Some((fields.next()?.ok()?, fields.next()?.ok()?))
        })
        .collect();
    // Each process is in the table once, so the walk ends after at most its length.
    let mut tree = vec![leader];
    let mut at = 0;
    while let Some(&parent) = tree.get(at) {
        tree.extend(
            (parents.iter())
                .filter(|(_, of)| *of == parent)
                .map(|(process, _)| *process),
        );
        at += 1;
    }
    let mut targets: Vec<String> = tree.iter().map(u32::to_string).collect();
    targets.push(format!("-{leader}"));
    let mut kill = Command::new("kill");
    kill.args(["-KILL", "--"]).args(&targets);
    // `kill` exits with 1 when a process of the list ended meanwhile, which needs no kill.
    match finished(&kill, PROBE)? {
        (Status::Exited(0 | 1), ..) => Ok(()),
        (status, _, err) => Err(format!("kill: {}\n{}", status.ended(Some(PROBE)), err.trim())),
    }
}

/// The soak runs on macOS and Linux only ([`soak`]).
#[cfg(not(unix))]
fn end_tree(_: u32) -> Result<(), String> {
    Err("the soak runs on macOS and Linux".to_owned())
}

/// Copies tracked changes onto a clean worktree at the same commit. A client can still hold the source index lock.
fn copy_work(source: &Path, clean: &Path, patch: &Path) -> Result<(), String> {
    output(
        run::git(source)
            .args([
                "--no-optional-locks",
                "diff",
                "--binary",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--output",
            ])
            .arg(patch)
            .args(["HEAD", "--"]),
        GIT,
    )?;
    if fs::metadata(patch).map_err(named(&patch))?.len() > 0 {
        output(
            run::git(clean).args(["apply", "--whitespace=nowarn", "--"]).arg(patch),
            GIT,
        )?;
    }
    Ok(())
}

/// The most time of a `git` command of the soak, such as `git worktree add` of a corpus project.
const GIT: Duration = Duration::from_secs(10 * 60);

/// The most time of `ps` or `lsof`.
const PROBE: Duration = Duration::from_secs(60);

/// The trimmed standard output of `git <args>` in `dir`, which must exit with 0 within [`GIT`].
fn git<S: AsRef<OsStr>>(dir: &Path, args: impl IntoIterator<Item = S>) -> Result<String, String> {
    output(run::git(dir).args(args), GIT)
}

/// Adds the worktree `tree` to the repository `dir`, detached at `commit`.
fn add_tree(dir: &Path, tree: &Path, commit: &str) -> Result<(), String> {
    let add = ["worktree", "add", "-q", "--detach"].map(OsStr::new);
    git(dir, add.into_iter().chain([tree.as_os_str(), commit.as_ref()])).map(drop)
}

/// The trimmed standard output of `command`, which must exit with 0 within `deadline` ([`finished`]).
fn output(command: &Command, deadline: Duration) -> Result<String, String> {
    match finished(command, deadline)? {
        (Status::Exited(0), out, _) => Ok(out.trim().to_owned()),
        (status, _, err) => Err(format!(
            "{} {:?}: {}\n{}",
            command.get_program().display(),
            command.get_args().collect::<Vec<_>>(),
            status.ended(Some(deadline)),
            err.trim()
        )),
    }
}

/// How `command` ended within `deadline`, with its standard output and its standard error. A run past the deadline ends
/// its tree ([`lab::completed`]).
fn finished(command: &Command, deadline: Duration) -> Result<(Status, String, String), String> {
    let program = command.get_program();
    let spec = ProcessSpec {
        program: found(program).ok_or_else(|| format!("{} is in no directory of PATH", program.display()))?,
        deadline: Some(deadline),
        stdout: true,
        ..lab::spec(command)
    };
    let (_, status, out, err) = lab::completed(&spec)?;
    Ok((status, out, err))
}

/// Runs `command` to its end as a [`client`] with the log `log`, and fails when it fails.
fn succeed(command: Command, log: &Path) -> Result<(), String> {
    let ran = client(command, Fate::End, log)?;
    if ran.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{log}: {}",
            ran.status,
            log = log.with_extension("err").display()
        ))
    }
}

/// The milliseconds of `elapsed`.
fn millis(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// The random choices of one step: SplitMix64, started from the seed of the run mixed with the mix of the index of the
/// step ([`mix`]). So a step makes the same choices in each run of its seed, and two seeds that differ in few bits start
/// apart at each step.
struct Rng(u64);

/// The output function of SplitMix64.
const fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

impl Rng {
    const fn new(seed: u64, step: u64) -> Self {
        Self(mix(seed ^ mix(step)))
    }

    const fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        mix(self.0)
    }

    /// A number below `bound`, or 0 for a bound of 0.
    const fn below(&mut self, bound: u64) -> u64 {
        match self.next().checked_rem(bound) {
            Some(value) => value,
            None => 0,
        }
    }

    /// An index of a list of `len` items, or 0 for an empty list.
    fn index(&mut self, len: usize) -> usize {
        usize::try_from(self.below(len as u64)).unwrap_or_default()
    }

    /// One of `choices` by its weight. With no weight above 0, the first one.
    fn pick<T: Copy>(&mut self, choices: &[(u64, T)]) -> T {
        let mut at = self.below(choices.iter().map(|&(weight, _)| weight).sum());
        for &(weight, choice) in choices {
            if at < weight {
                return choice;
            }
            at -= weight;
        }
        choices[0].1
    }
}

#[cfg(test)]
mod tests {
    use super::{Client, Fate, Rng, Verb, comparable, digests};
    use std::{fs, path::Path, time::Duration};

    use crate::scratch::Scratch;

    /// The clean comparison must see the tracked working bytes when another process holds the source index lock.
    /// A stash fails at that lock. The comparison must copy binary edits and deletions and omit untracked files.
    #[test]
    fn the_clean_comparison_reads_changes_with_the_source_index_locked() {
        let root = Scratch::new("soak-index").unwrap();
        let source = root.join("source");
        let clean = root.join("clean");
        fs::create_dir(&source).unwrap();
        super::git(&source, ["init", "-q"]).unwrap();
        fs::write(source.join("binary"), [0, 255, 1]).unwrap();
        fs::write(source.join("remove"), "remove me").unwrap();
        super::git(&source, ["add", "."]).unwrap();
        super::git(&source, ["commit", "-qm", "Initial files"]).unwrap();
        super::add_tree(&source, &clean, "HEAD").unwrap();
        fs::write(source.join("binary"), [0, 128, 2]).unwrap();
        fs::remove_file(source.join("remove")).unwrap();
        fs::write(source.join("untracked"), "local").unwrap();
        fs::write(source.join(".git/index.lock"), "held").unwrap();
        super::copy_work(&source, &clean, &root.join("tracked.patch")).unwrap();
        assert_eq!(fs::read(clean.join("binary")).unwrap(), [0, 128, 2]);
        assert!(!clean.join("remove").exists());
        assert!(!clean.join("untracked").exists());
        assert_eq!(fs::read(source.join(".git/index.lock")).unwrap(), b"held");
    }

    /// Contract ([`Ran::failed`]): a client fails for each end that no command of `sr` gives. After its SIGINT, an end by
    /// SIGINT or with 130 passes, and an end by another signal fails. An end with 1 of a client that runs to its end
    /// passes for a build with errors (SR5003) and fails for another error of `sr`, such as SR5002. Catches the
    /// acceptance of each signal after SIGINT, and a client that ends with 1 for a defect of `sr` and passes. Oracle:
    /// the rules of the module docs, by hand.
    #[cfg(unix)]
    #[test]
    fn a_client_fails_for_each_end_that_no_command_of_sr_gives() {
        use super::Ran;
        use std::{os::unix::process::ExitStatusExt, process::ExitStatus};
        let dir = Scratch::new("soak-ends").unwrap();
        let log = dir.join("client");
        let ran = |raw: i32| Ran {
            status: ExitStatus::from_raw(raw),
            elapsed: Duration::ZERO,
            signaled: true,
        };
        let client = |fate| Client {
            tree: 0,
            verb: Verb::Build,
            fate,
        };
        let interrupted = client(Fate::Interrupt(Duration::ZERO));
        let (sigint, sigterm, exit) = (2, 15, |code: i32| code << 8);
        let ends = [ran(sigint), ran(exit(130)), ran(sigterm)].map(|ran| ran.failed(&interrupted, &log).unwrap());
        assert_eq!(ends, [false, false, true]);
        let ended = client(Fate::End);
        let error = |code: &str| {
            format!("{{\"type\":\"diagnostic\",\"severity\":\"error\",\"code\":\"{code}\",\"message\":\"\"}}\n")
        };
        let failed = ["SR5003", "SR5002"].map(|code| {
            fs::write(log.with_extension("out"), error(code)).unwrap();
            ran(exit(1)).failed(&ended, &log).unwrap()
        });
        assert_eq!(failed, [false, true]);
    }

    /// The 56 bytes of a 64-bit Mach-O file with one load command, `LC_UUID`, whose payload is 16 bytes `uuid`.
    fn macho(uuid: u8) -> Vec<u8> {
        let mut bytes = vec![0; 56];
        bytes[..4].copy_from_slice(&0xfeed_facf_u32.to_le_bytes());
        bytes[16..20].copy_from_slice(&1_u32.to_le_bytes());
        bytes[32..36].copy_from_slice(&0x1b_u32.to_le_bytes());
        bytes[36..40].copy_from_slice(&24_u32.to_le_bytes());
        bytes[40..].fill(uuid);
        bytes
    }

    /// A debug bundle `<name>.dSYM` below `dir`, as ld64 and dsymutil write one: its property list, its DWARF file of
    /// Mach-O, and its relocation map, which names its binary by `binary`.
    fn bundle(dir: &Path, name: &str, (uuid, plist, binary): (u8, &str, &str)) -> std::path::PathBuf {
        let bundle = dir.join(name).with_extension("dSYM");
        let contents = bundle.join("Contents");
        for (path, bytes) in [
            (contents.join("Info.plist"), plist.as_bytes().to_vec()),
            (contents.join("Resources/DWARF/rg"), macho(uuid)),
            (
                contents.join("Resources/Relocations/aarch64/rg.yml"),
                format!("---\ntriple: 'arm64-apple-darwin'\nbinary-path: '{binary}'\nrelocations: []\n...\n")
                    .into_bytes(),
            ),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        bundle
    }

    /// Contract ([`digests`]): a final file that is a directory, such as the debug bundle `rg.dSYM` of a build for CI on
    /// macOS, gives the digest of each file below it, in order. The `LC_UUID` of a Mach-O member and the line
    /// `binary-path` of the relocation map do not count, because the store decides them. Catches the read of a
    /// directory as a file, which stopped the run, and a difference of two stores from those fields alone. Oracle: the
    /// bundles, by hand: two that differ only in those fields, and one with another property list.
    #[test]
    fn a_debug_bundle_counts_each_file_but_its_store_paths() {
        let dir = Scratch::new("soak-bundle").unwrap();
        let files = |bundle: &Path| -> Vec<(std::path::PathBuf, String)> {
            (digests(bundle).unwrap().into_iter())
                .map(|(path, digest)| (path.strip_prefix(bundle).unwrap().to_path_buf(), digest))
                .collect()
        };
        let one = files(&bundle(&dir, "one", (1, "plist", "/one/store/rg")));
        let two = files(&bundle(&dir, "two", (2, "plist", "/two/store/rg")));
        let other = files(&bundle(&dir, "other", (1, "another plist", "/one/store/rg")));
        // A path compares by its components, so the separator of the host does not count.
        let names: Vec<&Path> = one.iter().map(|(path, _)| path.as_path()).collect();
        assert_eq!(
            names,
            [
                "Contents/Info.plist",
                "Contents/Resources/DWARF/rg",
                "Contents/Resources/Relocations/aarch64/rg.yml"
            ]
            .map(Path::new)
        );
        assert_eq!(one, two);
        assert_ne!(one[0], other[0]);
        assert_eq!(one[1..], other[1..]);
    }

    /// Contract ([`comparable`]): a clean run checks each client that runs to its end and is no `sr store gc`, but a
    /// build for CI whose tree has a client of `sr build` or `sr test`. Those write other bytes to the final files that a
    /// build for CI compares after the burst. Catches a false difference of a build for CI beside a build of its tree.
    /// Oracle: the burst, by hand.
    #[test]
    fn a_build_for_ci_beside_a_build_of_its_tree_is_no_sample() {
        let client = |tree, verb, fate| Client { tree, verb, fate };
        let killed = Fate::Kill(Duration::ZERO);
        let clients = [
            client(0, Verb::Ci, Fate::End),
            client(0, Verb::Build, Fate::End),
            client(1, Verb::Ci, Fate::End),
            client(1, Verb::Check, Fate::End),
            client(1, Verb::Gc, Fate::End),
            client(1, Verb::Test, killed),
            client(2, Verb::Ci, Fate::End),
            client(2, Verb::Check, Fate::End),
        ];
        assert_eq!(comparable(&clients), [1, 3, 6, 7]);
    }

    /// Contract ([`Rng::new`]): the choices of a step mix the seed with the mix of the index of the step. The earlier
    /// start, the seed XOR the index times the golden ratio of SplitMix64, gave seed 0 at step 1 the choices of seed
    /// 0x9e3779b97f4a7c15 at step 0. Catches that start. Oracle: the earlier start, by hand.
    #[test]
    fn a_step_of_one_seed_makes_no_choice_of_another_seed() {
        let mut one = Rng::new(0, 1);
        let mut other = Rng::new(0x9e37_79b9_7f4a_7c15, 0);
        assert_ne!(one.next(), other.next());
    }

    /// Contract ([`super::end_tree`]): the end of the tree of a client reaches a descendant that leads a session of its
    /// own, as each child that `sr` starts does. Catches a kill of the process group alone, which leaves such a child
    /// running. Oracle: the state of the child in `/proc` after the end.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_end_of_a_tree_reaches_a_child_that_leads_a_session_of_its_own() {
        use std::io::BufRead;
        let mut command = std::process::Command::new("sh");
        command
            .args(["-c", "setsid sleep 300 & echo $!; wait"])
            .stdout(std::process::Stdio::piped());
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut shell = command.spawn().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(shell.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let child = line.trim().to_owned();
        super::end_tree(shell.id()).unwrap();
        shell.wait().unwrap();
        // The child ends, and init reaps it: it is gone, or a zombie for a moment.
        let gone = (0..100).any(|_| {
            let state = fs::read_to_string(format!("/proc/{child}/stat"));
            let ended = state.as_deref().map_or(true, |stat| stat.contains(") Z "));
            if !ended {
                std::thread::sleep(Duration::from_millis(50));
            }
            ended
        });
        assert!(gone, "process {child} still runs");
    }
}
