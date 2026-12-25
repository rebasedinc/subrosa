//! `cargo xtask compat list|run`: the compatibility gate on the crates of crates.io. The owner runs it by
//! hand, outside the merge gate.
//!
//! `compat list [--count N]` writes [`LIST`]: the `N` crates with the most downloads of all time (1,000 by default),
//! each at its newest stable version, and the time of the list. It reads the web API of crates.io, one page of 100
//! crates each second.
//!
//! `compat run [--count N] [--jobs J] [--seconds S] [--work DIR] [NAME...]` judges each crate of the list, the first
//! `N` crates, or each named crate. For each crate, a child of this binary (`compat crate`) gets the archive of the
//! version from crates.io. The unpack of subrosa checks it against the checksum of the index. Cargo resolves its lock at
//! the time of the list. Then the ecosystem oracle ([`crate::oracle`]) compares the build and the tests of the crate
//! under subrosa with those under Cargo. `J` crates run at once (1 by default). Each crate has a bound of `S` seconds
//! (1,800 by default). Each crate gets one class:
//!
//! - `equal`: each tool builds each unit, and the oracle explains each difference.
//! - `subrosa`: a difference that the oracle cannot explain, or a failure of subrosa alone.
//! - `boundary`: subrosa refuses the crate with a code of [`BOUNDARIES`].
//! - `timeout`: the crate ran longer than its bound.
//! - `cargo`: Cargo fails. This is the baseline of Cargo.
//! - `prerequisite`: a build script or a link fails under Cargo. The usual cause is a native library or a tool that
//!   the host lacks.
//!
//! The classes of Cargo come first: a crate that fails under Cargo is `cargo` or `prerequisite`, also when subrosa
//! fails. Each default directory under `~/.cache/subrosa-bench/compat` identifies one candidate and its tools. `DIR` holds the logs of each crate in `DIR/<name>-<version>`.
//! The project of a crate that is not `equal` stays there, for `cargo xtask oracle --project`. Each crate gets one line
//! in `DIR/results.jsonl` ([`record`]). A run skips each crate that has a line for this list, unless it names the
//! crate. Then it prints the count of each class and the share of the crates that build as under Cargo. It also writes
//! them to `DIR/summary.txt`. The share leaves out the crates of `cargo` and `prerequisite`, because Cargo does not
//! build them on this host. The run fails when the share is below the floor of 98%, or when a crate did not run.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Write as _,
    fs,
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use subrosa::{
    digest::{B3, Sha256},
    format::{index, json::Writer, semver::Version, toml::Datetime},
    source::archive::Unpack,
    sys::{
        net::client::{Class, Config, Method, Net, Part, Request},
        rt::Runtime,
    },
};

use crate::{
    bench::{self, Oracle},
    lab,
    oracle::Json,
    run::{self, RustcVersion, named, read, root, write},
};

const USAGE: &str = "usage: cargo xtask compat list [--count N]\n       cargo xtask compat run [--count N] [--jobs J] \
                     [--seconds S] [--work DIR] [NAME...]";

/// The list of crates, under the root of the repository.
const LIST: &str = "benches/compat/crates.txt";

const COUNT: usize = 1000;

/// The crates of one page of the web API of crates.io: its largest page.
const PAGE: usize = 100;

/// The most bytes of one page of the web API or of one index file. The index file of a crate with many versions holds
/// a few MiB.
const BODY: usize = 16 << 20;

const INDEX: &str = "https://index.crates.io/";

/// The bound of the time of one crate by default, in seconds. The oracle builds the crate two times with each tool, and
/// runs its tests with each tool.
const SECONDS: u64 = 1800;

/// The share of the judged crates that must build as under Cargo, in percent.
const FLOOR: usize = 98;

/// The classes of a crate, in the order of the summary. The last two are the classes of Cargo.
const CLASSES: [&str; 6] = ["equal", "subrosa", "boundary", "timeout", "cargo", "prerequisite"];

/// The codes of the refusals that `src/cli/surface/codes.rs` documents as behaviors that subrosa leaves out on
/// purpose. SR5011 is a build script that runs a command of `$CARGO` that subrosa does not answer, such as a nested
/// build. SR5014 is a toolchain of a host that the tracer does not serve. A crate that one of them stops is a native
/// boundary, not a difference.
const BOUNDARIES: [&str; 2] = ["SR5011", "SR5014"];

/// The steps of the oracle that are neither Cargo nor subrosa. A failure of one of them stops the run of the crate, and
/// gives it no class.
const HARNESS: [&str; 3] = ["build subrosa", "export the project at HEAD", "unpack"];

/// The logs of the oracle that a crate keeps: each tool, for each request.
const LOGS: [&str; 4] = ["cargo-build.log", "cargo-test.log", "sr-build.log", "sr-test.log"];

/// The file in the directory of a crate where its child writes its record.
const RECORD: &str = "record.json";

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    match args {
        [verb, rest @ ..] if verb == "list" => list(rest),
        [verb, rest @ ..] if verb == "build" => projects("build", rest),
        [verb, selector] if verb == "select" => selection(selector),
        [verb, name, version, dir] if verb == "unpack" => {
            let (name, version) = entry(name, version)?;
            let dir = Path::new(dir);
            unpack(&name, &version, dir, &dir.join("project"))
        }
        [verb, rest @ ..] if verb == "run" => judge_all(rest),
        [verb, name, version, published, dir] if verb == "crate" => judge(name, version, published, Path::new(dir)),
        _ => Err(USAGE.to_owned()),
    }
}

/// Compares a selection of public projects on this host, with the `sr` of `--sr` or that of this checkout.
pub(crate) fn projects(operation: &str, args: &[String]) -> Result<(), String> {
    let (args, sr) = match args {
        [args @ .., flag, sr] if flag == "--sr" => {
            let sr = Path::new(sr).with_extension(env::consts::EXE_EXTENSION);
            (args, Some(fs::canonicalize(&sr).map_err(named(&sr))?))
        }
        _ => (args, None),
    };
    let selector = match args {
        [] if operation == "resolution" => "all",
        [selector] => selector,
        _ => return Err("give one project selection, such as pinned, top:100 or tokio,serde, then --sr PATH".into()),
    };
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let run = |title: &str, script: &str, args: &[&str]| {
        let mut command = python(script);
        command.args(args).env("XTASK", &exe);
        if let Some(sr) = &sr {
            command.env("SR", sr);
        }
        run::step(title, run::qualified(&mut command))
    };
    if (operation, selector) == ("migration", "pinned") {
        run("migration skill", "skill.py", &[])?;
    }
    run(operation, "projects.py", &[operation, selector])
}

/// Python with the program `script` of the comparisons. It keeps the working directory, which a selection can name.
fn python(script: &str) -> Command {
    let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
    command.arg("-B").arg(root().join("benches").join(script));
    command
}

/// Write the publication cutoff and the exact roots. Never replace the committed compatibility list.
fn selection(selector: &str) -> Result<(), String> {
    let published = cutoff()?;
    let mut roots = BTreeSet::new();
    if selector == "pinned" {
        // Cargo alone builds none of these three, and their checkouts hold up to 150,000 files.
        let projects = bench::CORPUS.iter().chain(bench::LARGE);
        for project in projects.filter(|project| !["bun", "rust", "servo"].contains(&project.name)) {
            let repository = project
                .url
                .trim_start_matches("https://github.com/")
                .trim_end_matches(".git");
            // A free machine cannot build the others in the time of a check. On Windows, their copies alone take too long,
            // and neither tool builds axum, because its examples link `libpq`.
            let plan = match project.oracle {
                _ if cfg!(windows) && project.name == "axum" => continue,
                Oracle::Build(_) => "",
                _ if cfg!(windows) => continue,
                _ => " plan",
            };
            roots.insert(format!("github:{repository} {}{plan}\n", project.rev));
        }
    } else if let Some(text) = selector.strip_prefix("top:") {
        let count: usize = number(text)?;
        if count > 100_000 {
            return Err("select at most 100000 crates by rank".into());
        }
        roots.extend(popular(count)?);
    } else {
        let runtime = Runtime::new().map_err(|error| error.to_string())?;
        let net = Net::new(Config::default());
        for item in selector.split(',').map(str::trim) {
            let (name, version) = item.split_once('@').map_or((item, None), |(n, v)| (n, Some(v)));
            if !valid_name(name) {
                return Err(format!("invalid crate name `{name}`"));
            }
            let url = format!("{INDEX}{}", index::path(name));
            let file = runtime.run(async |_| body(&net, &url).await)?;
            let selected = file
                .split(|&byte| byte == b'\n')
                .filter_map(index::read)
                .filter(|record| !record.yanked && record.name == name)
                .map(|record| record.vers)
                .filter(|v| version.map_or_else(|| v.pre.is_empty(), |exact| v.to_string() == exact))
                .max()
                .ok_or_else(|| format!("no eligible crates.io version for {item}"))?;
            if !roots.insert(format!("{name} {selected}\n")) {
                return Err(format!("duplicate selection {name} {selected}"));
            }
        }
    }
    println!("{published}");
    for root in roots {
        print!("{root}");
    }
    Ok(())
}

/// `compat list`: writes [`LIST`] from the web API of crates.io.
fn list(args: &[String]) -> Result<(), String> {
    let count = match args {
        [] => COUNT,
        [flag, count] if flag == "--count" => number(count)?,
        _ => return Err(USAGE.to_owned()),
    };
    let published = cutoff()?;
    let lines = popular(count)?;
    let text = format!(
        "# The crates of crates.io with the most downloads of all time, each at its newest stable version, at the time \
         of\n# `published`. `cargo xtask compat list --count {count}` writes this file. `cargo xtask compat run` reads \
         it.\npublished = {published}\n{}",
        lines.concat()
    );
    let path = root().join(LIST);
    write(&path, text)?;
    eprintln!("wrote {count} crates to {LIST}");
    Ok(())
}

/// The publication cutoff shared by the selection and each Cargo lock.
fn cutoff() -> Result<String, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?;
    Ok(Datetime::utc(i64::try_from(now.as_secs()).map_err(|error| error.to_string())?).to_string())
}

/// The newest stable version of each of the first `count` crates by lifetime downloads.
fn popular(count: usize) -> Result<Vec<String>, String> {
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    let net = Net::new(Config::default());
    let mut lines = Vec::new();
    let mut seen = BTreeSet::new();
    let mut query = format!("?page=1&per_page={PAGE}&sort=downloads");
    // A crate with no stable version takes no line, so the list can need one more page.
    for page in 0..=count.div_ceil(PAGE) {
        if lines.len() == count || query.is_empty() {
            break;
        }
        // The policy of crates.io for crawlers asks for at most one request each second.
        if page > 0 {
            thread::sleep(Duration::from_secs(1));
        }
        let url = format!("https://crates.io/api/v1/crates{query}");
        let body = runtime.run(async |_| body(&net, &url).await)?;
        let document = Json::parse(&String::from_utf8_lossy(&body))?;
        for krate in document.get("crates").items() {
            let version = krate.get("max_stable_version").text();
            if !version.is_empty() && lines.len() < count && seen.insert(krate.get("name").text().to_owned()) {
                let (name, version) = entry(krate.get("name").text(), version)?;
                lines.push(format!("{name} {version}\n"));
            }
        }
        document.get("meta").get("next_page").text().clone_into(&mut query);
    }
    if lines.len() < count {
        return Err(format!(
            "crates.io lists {} crates with a stable version, not {count}",
            lines.len()
        ));
    }
    Ok(lines)
}

/// `compat run`: judges each selected crate of the list that has no record, then prints the summary.
fn judge_all(args: &[String]) -> Result<(), String> {
    let (mut count, mut jobs, mut seconds) = (None, 1, SECONDS);
    let (mut work, mut names) = (None, Vec::new());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("`{arg}` needs a value\n{USAGE}"));
        match arg.as_str() {
            "--count" => count = Some(number(value()?)?),
            "--jobs" => jobs = number(value()?)?,
            "--seconds" => seconds = number(value()?)?,
            "--work" => work = Some(PathBuf::from(value()?)),
            flag if flag.starts_with('-') => return Err(format!("unexpected flag `{flag}`\n{USAGE}")),
            name => names.push(name),
        }
    }
    // Each crate builds with each core, so more jobs than cores give no gain.
    let cores = thread::available_parallelism().map_or(1, std::num::NonZero::get);
    if jobs > cores {
        return Err(format!("--jobs takes 1 to {cores}, the count of cores"));
    }
    let (published, crates) = read_list()?;
    if let Some(name) = names
        .iter()
        .find(|name| !crates.iter().any(|(listed, _)| listed == *name))
    {
        return Err(format!("{LIST} lists no crate `{name}`"));
    }
    // Each crate once, in the order of the list.
    let selected: Vec<&(String, Version)> = match names.is_empty() {
        true => crates.iter().take(count.unwrap_or(crates.len())).collect(),
        false => crates
            .iter()
            .filter(|(name, _)| names.contains(&name.as_str()))
            .collect(),
    };
    let binary = run::build_sr("build subrosa")?;
    let driver = env::current_exe().map_err(|error| error.to_string())?;
    let fingerprint = identity(&binary, &driver, jobs, seconds)?;
    let work = work.unwrap_or_else(|| {
        bench::bench_dir()
            .join("compat")
            .join(B3::of(fingerprint.as_bytes()).hex().digits(64))
    });
    fs::create_dir_all(&work).map_err(named(&work))?;
    // A path through a link, such as the temporary directory of macOS, reaches the tools in two forms, and the oracle
    // names only one of them.
    let work = fs::canonicalize(&work).map_err(named(&work))?;
    let results = work.join("results.jsonl");
    let _lock = subrosa::sys::fs::lock_file(&work.join("compat.lock")).map_err(named(&work))?;
    let identity_path = work.join("identity");
    match fs::read_to_string(&identity_path) {
        Ok(previous) if previous == fingerprint => {}
        Err(error)
            if error.kind() == ErrorKind::NotFound
                && match results.metadata() {
                    Ok(file) => file.len() == 0,
                    Err(error) if error.kind() == ErrorKind::NotFound => true,
                    Err(error) => return Err(named(&results)(error)),
                } =>
        {
            write(&identity_path, &fingerprint)?
        }
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(named(&identity_path)(error)),
        _ => {
            return Err(format!(
                "{} contains records for another or unknown candidate. Choose a fresh --work directory",
                work.display()
            ));
        }
    }
    let done = classes(&results, &published)?;
    let pending: Vec<&(String, Version)> = (selected.iter().copied())
        .filter(|(name, version)| !names.is_empty() || !done.contains_key(&(name.clone(), version.to_string())))
        .collect();
    eprintln!(
        "{} crates of the list of {published}, {} to run",
        selected.len(),
        pending.len()
    );
    let exe = work.join("xtask").with_extension(env::consts::EXE_EXTENSION);
    if !pending.is_empty() {
        let candidate = work.join("sr").with_extension(env::consts::EXE_EXTENSION);
        run::replace(&binary, &candidate)?;
        run::replace(&driver, &exe)?;
        if identity(&candidate, &exe, jobs, seconds)? != fingerprint {
            return Err("the candidate or its tools changed during qualification. Run the command again".to_owned());
        }
    }
    let file = (fs::OpenOptions::new().create(true).append(true).open(&results)).map_err(named(&results))?;
    let (file, next, failed) = (Mutex::new(file), AtomicUsize::new(0), Mutex::new(Vec::new()));
    let deadline = Duration::from_secs(seconds);
    thread::scope(|scope| {
        for _ in 0..jobs.min(pending.len()) {
            scope.spawn(|| {
                while let Some((name, version)) = pending.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let line = child(&exe, (name, version), &published, &work, deadline).and_then(|line| {
                        let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
                        writeln!(file, "{line}").map_err(named(&results))?;
                        Json::parse(&line)
                    });
                    match line {
                        Ok(record) => eprintln!(
                            "{name} {version}: {} in {} s. {}",
                            record.get("class").text(),
                            record.get("seconds").number(),
                            record.get("reason").text()
                        ),
                        Err(error) => {
                            eprintln!("error: {name} {version}: {error}");
                            failed
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(format!("{name} {version}"));
                        }
                    }
                }
            });
        }
    });
    let host = RustcVersion::host()?;
    let (text, holds) = summary(&selected, &classes(&results, &published)?, &published, &host);
    print!("{text}");
    write(work.join("summary.txt"), &text)?;
    let failed = failed.into_inner().unwrap_or_else(PoisonError::into_inner);
    if !failed.is_empty() {
        return Err(format!("{} crates did not run: {}", failed.len(), failed.join(", ")));
    }
    if !holds {
        return Err(format!("the floor of {FLOOR}% does not hold"));
    }
    Ok(())
}

/// Identifies the executables and crate list used by each verdict. The compiler identifies the host and its backend.
fn identity(binary: &Path, driver: &Path, jobs: usize, seconds: u64) -> Result<String, String> {
    let digest = |path: &Path| {
        fs::File::open(path)
            .and_then(|mut file| B3::read(&mut file))
            .map_err(named(path))
    };
    let compiler = run::probe("rustc", &["-vV"])?;
    let sysroot = PathBuf::from(run::probe("rustc", &["--print", "sysroot"])?.trim()).join("bin");
    let mut identity = format!("{compiler}\nhost {}\njobs {jobs}\nseconds {seconds}\n", env::consts::OS);
    for (name, path) in [
        ("sr", binary),
        ("oracle", driver),
        ("list", &root().join(LIST)),
        (
            "cargo",
            &sysroot.join("cargo").with_extension(env::consts::EXE_EXTENSION),
        ),
        (
            "rustc",
            &sysroot.join("rustc").with_extension(env::consts::EXE_EXTENSION),
        ),
    ] {
        writeln!(identity, "{name} {}", digest(path)?).expect("writing to a String is infallible");
    }
    Ok(identity)
}

/// Runs `compat crate` for one crate within `deadline`, and gives the line of its record. A crate that passes its
/// deadline gets the class `timeout`, and its directory stays as the end of the deadline left it.
fn child(
    exe: &Path,
    (name, version): (&str, &Version),
    published: &str,
    work: &Path,
    deadline: Duration,
) -> Result<String, String> {
    let dir = work.join(format!("{name}-{version}"));
    let mut command = Command::new(exe);
    command
        .env(
            crate::oracle::BINARY,
            work.join("sr").with_extension(env::consts::EXE_EXTENSION),
        )
        .args(["compat", "crate", name, &version.to_string(), published])
        .arg(&dir)
        .current_dir(work);
    let started = Instant::now();
    match lab::timed(&command, deadline) {
        Ok(_) => {
            let path = dir.join(RECORD);
            let line = read(&path)?;
            fs::remove_file(&path).map_err(named(&path))?;
            Ok(line)
        }
        Err(_) if started.elapsed() >= deadline => {
            // A crate that passed its bound before the oracle started has no log.
            let log = fs::read_to_string(dir.join("oracle.log")).unwrap_or_default();
            let last = (log.lines().rev()).find_map(|line| line.strip_prefix("── "));
            let verdict = Verdict {
                class: "timeout",
                owner: "harness".to_owned(),
                reason: format!(
                    "it ran longer than {} s, in the step `{}`",
                    deadline.as_secs(),
                    last.unwrap_or("before the oracle")
                ),
                oracle: false,
            };
            Ok(record(
                (name, &version.to_string(), published),
                &verdict,
                started.elapsed().as_secs(),
            ))
        }
        Err(error) => Err(error),
    }
}

/// `compat crate NAME VERSION PUBLISHED DIR`: the child of `compat run` for one crate. It unpacks the crate into `DIR`,
/// resolves its lock at `PUBLISHED`, runs the oracle on it, and writes its record into `DIR/record.json`. It fails only
/// when it cannot judge the crate.
fn judge(name: &str, version: &str, published: &str, dir: &Path) -> Result<(), String> {
    let started = Instant::now();
    let (name, version) = entry(name, version)?;
    let stem = format!("{name}-{version}");
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(format!("{}: {error}", dir.display())),
        _ => fs::create_dir_all(dir).map_err(named(&dir))?,
    }
    let project = dir.join(&stem);
    unpack(&name, &version, dir, &project)?;
    let verdict = match lock(&name, &project, published)? {
        Some(verdict) => verdict,
        None => oracle(&name, &project, dir)?,
    };
    if verdict.class == "equal" {
        fs::remove_dir_all(&project).map_err(named(&project))?;
    }
    let line = record(
        (&name, &version.to_string(), published),
        &verdict,
        started.elapsed().as_secs(),
    );
    write(dir.join(RECORD), line)
}

/// Gets the archive of `name` `version` from crates.io, and unpacks it into `project`. The unpack of subrosa checks the
/// checksum of the index and each entry, into a store under `dir` that it removes after.
pub(crate) fn unpack(name: &str, version: &Version, dir: &Path, project: &Path) -> Result<(), String> {
    let store = dir.join("unpack");
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    let net = Net::new(Config::default());
    let tree = runtime.run(async |context| {
        let config = index::config(&body(&net, &format!("{INDEX}config.json")).await?)
            .ok_or("the index of crates.io serves no valid config.json")?;
        let file = body(&net, &format!("{INDEX}{}", index::path(name))).await?;
        let record = (file.split(|&byte| byte == b'\n').filter_map(index::read))
            .find(|record| record.vers == *version)
            .ok_or_else(|| format!("the index of crates.io has no {name} {version}"))?;
        let checksum: Sha256 = format!("sha256:{}", record.cksum)
            .parse()
            .map_err(|_| format!("the index gives {name} {version} the checksum `{}`", record.cksum))?;
        let mut unpack = Unpack::new(context, &store, ("crates-io", name, version), checksum, None)
            .map_err(|error| error.to_string())?;
        let url = config.download(name, version, &record.cksum);
        get(&net, &url, |bytes| {
            unpack.feed(bytes).map_err(|error| format!("{url}: {error}"))
        })
        .await?;
        unpack.finish().map_err(|error| format!("{url}: {error}"))
    })?;
    fs::rename(&tree, project).map_err(named(project))?;
    fs::remove_dir_all(&store).map_err(named(&store))
}

/// Resolves the lock of `project` at `published` with the pinned Cargo, then commits the crate and its lock for the
/// export of the oracle. Gives the verdict `cargo` when Cargo finds no versions for the dependencies.
pub(crate) fn lock(name: &str, project: &Path, published: &str) -> Result<Option<Verdict>, String> {
    // The archive can hold a lock. The unpack makes each file read-only, so Cargo cannot write over it.
    let packaged = project.join("Cargo.lock");
    match fs::remove_file(&packaged) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(format!("{}: {error}", packaged.display())),
        _ => {}
    }
    crate::oracle::prepare_home(project)?;
    let mut command = crate::oracle::cargo_in(
        project,
        &["-Zunstable-options", "generate-lockfile", "--publish-time", published],
    );
    if let Err(error) = run::output(&mut command) {
        // No versions resolve: the crate fails under Cargo for each user at this time. Each other error, such as one of
        // the network, stops the run of this crate.
        let unresolved = error
            .lines()
            .find(|line| line.contains("failed to select a version") || line.contains("no matching package"));
        return match unresolved {
            Some(line) => Ok(Some(Verdict {
                class: "cargo",
                owner: name.to_owned(),
                reason: line.trim().to_owned(),
                oracle: false,
            })),
            None => Err(error),
        };
    }
    bench::git(
        project,
        &["init", "-q", "--object-format=sha1", "--initial-branch=main"],
    )?;
    // `--force`: the archive can hold a file that its own `.gitignore` names.
    bench::git(project, &["add", "--all", "--force"])?;
    bench::git(project, &["commit", "-q", "-m", "crate"])?;
    Ok(None)
}

/// Runs the oracle on `project` with its work in `dir/oracle`. Keeps its log and each log of [`LOGS`] in `dir`, removes
/// its work, which holds the builds of both tools, and gives the verdict.
fn oracle(name: &str, project: &Path, dir: &Path) -> Result<Verdict, String> {
    let error = |error: std::io::Error| error.to_string();
    let log = fs::File::create(dir.join("oracle.log")).map_err(error)?;
    let work = dir.join("oracle");
    let status = Command::new(env::current_exe().map_err(error)?)
        .arg("oracle")
        .arg("--project")
        .arg(project)
        .arg("--work")
        .arg(&work)
        .current_dir(dir)
        .stdout(log.try_clone().map_err(error)?)
        .stderr(log)
        .status()
        .map_err(|error| format!("the oracle cannot start: {error}"))?;
    let stem = project.file_name().unwrap_or_default();
    for log in LOGS {
        match fs::rename(work.join(stem).join(log), dir.join(log)) {
            // The oracle ended before this request.
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            moved => moved.map_err(|error| format!("{log}: {error}"))?,
        }
    }
    fs::remove_dir_all(&work).map_err(named(&work))?;
    // A log that the oracle did not reach is empty.
    let read = |file: &str| fs::read_to_string(dir.join(file)).unwrap_or_default();
    let oracle = read("oracle.log");
    // A failed oracle names the step that failed in its error, which is its last line of `error: `.
    let message = (oracle.lines().rev())
        .find_map(|line| line.strip_prefix("error: "))
        .filter(|_| !status.success());
    if let Some(message) = message.filter(|message| HARNESS.iter().any(|step| message.starts_with(step))) {
        return Err(format!("the oracle failed: {message}"));
    }
    let cargo = read(LOGS[0]) + &read(LOGS[1]);
    let sr = read(LOGS[2]) + &read(LOGS[3]) + &oracle;
    let verdict = |class, owner: &str, reason: &str| Verdict {
        class,
        owner: owner.to_owned(),
        reason: reason.trim().to_owned(),
        oracle: status.success(),
    };
    // Cargo fails in a build, or in a step of its own through `rustup run`: the vendor, the metadata, or the unit graph.
    let cargo_step = message.filter(|message| message.starts_with("cargo ") || message.starts_with("\"rustup\""));
    if let Some(first) = cargo.lines().find(|line| line.starts_with("error")).or(cargo_step) {
        let native = (cargo.lines()).find(|line| {
            line.contains("failed to run custom build command for `") || line.starts_with("error: linking with `")
        });
        if let Some(line) = native {
            return Ok(verdict("prerequisite", "host", line));
        }
        let line = cargo.lines().find(|line| line.contains("could not compile `"));
        let owner = line.and_then(|line| line.split('`').nth(1)).unwrap_or(name);
        return Ok(verdict("cargo", owner, line.unwrap_or(first)));
    }
    let errors = || {
        sr.lines()
            .map(str::trim_start)
            .filter(|line| line.starts_with("error[SR"))
    };
    let boundary = errors().find(|line| {
        (line.strip_prefix("error[").and_then(|rest| rest.split_once(']')))
            .is_some_and(|(code, _)| BOUNDARIES.contains(&code))
    });
    if let Some(line) = boundary {
        return Ok(verdict("boundary", "subrosa", line));
    }
    // A failure of subrosa where Cargo builds is a difference, also when the oracle explains it by features.
    if !status.success() || errors().next().is_some() {
        let difference = (oracle.lines()).find(|line| {
            [" in Cargo", " only in subrosa", " differs"]
                .iter()
                .any(|end| line.ends_with(end))
        });
        let reason = (difference.or_else(|| errors().next()).or(message)).unwrap_or("the oracle failed with no error");
        return Ok(verdict("subrosa", "subrosa", reason));
    }
    Ok(verdict("equal", "", ""))
}

/// The class of a crate, who acts on it, and why.
pub(crate) struct Verdict {
    class: &'static str,
    /// `subrosa`, `host`, `harness`, or the package that Cargo cannot build. Empty for `equal`.
    owner: String,
    /// The first line of the logs that shows the class. Empty for `equal`.
    reason: String,
    /// Whether the oracle explained each difference. For a class of Cargo, this tells whether subrosa had the outcome
    /// of Cargo.
    oracle: bool,
}

/// The line of the record of one crate of the list of `published` in `results.jsonl`. It holds `name`, `version`,
/// `published`, each field of the verdict, and `seconds`, the time of the crate.
fn record((name, version, published): (&str, &str, &str), verdict: &Verdict, seconds: u64) -> String {
    let mut w = Writer::new();
    w.object_start();
    for (key, value) in [
        ("name", name),
        ("version", version),
        ("published", published),
        ("class", verdict.class),
        ("owner", &verdict.owner),
        ("reason", &verdict.reason),
    ] {
        w.key(key);
        w.string(value);
    }
    w.key("oracle");
    w.bool(verdict.oracle);
    w.key("seconds");
    w.u64(seconds);
    w.object_end();
    w.finish()
}

/// The class of each crate of the list of `published` that `results` records, by name and version. The last line of a
/// crate counts.
fn classes(results: &Path, published: &str) -> Result<BTreeMap<(String, String), String>, String> {
    let text = match fs::read_to_string(results) {
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        read => read.map_err(named(&results))?,
    };
    let mut classes = BTreeMap::new();
    for (at, line) in text.lines().enumerate() {
        let record = Json::parse(line).map_err(|error| format!("{}:{}: {error}", results.display(), at + 1))?;
        if record.get("published").text() == published {
            let key = (record.get("name").text(), record.get("version").text());
            classes.insert(
                (key.0.to_owned(), key.1.to_owned()),
                record.get("class").text().to_owned(),
            );
        }
    }
    Ok(classes)
}

/// The summary of the `selected` crates of the list of `published` on `host`, with the class of each from `classes`,
/// and whether the floor holds.
fn summary(
    selected: &[&(String, Version)],
    classes: &BTreeMap<(String, String), String>,
    published: &str,
    host: &str,
) -> (String, bool) {
    let mut counts = [0_usize; CLASSES.len()];
    let mut missing = 0;
    for (name, version) in selected {
        let class = classes.get(&(name.clone(), version.to_string()));
        match class.and_then(|class| CLASSES.iter().position(|known| known == class)) {
            Some(at) => counts[at] += 1,
            None => missing += 1,
        }
    }
    let judged = selected.len() - missing - counts[4] - counts[5];
    let holds = missing == 0 && judged > 0 && counts[0] * 100 >= FLOOR * judged;
    let mut text = format!("{} crates of the list of {published} on {host}\n", selected.len());
    for (class, count) in CLASSES.iter().zip(counts) {
        write!(text, "{class} {count}, ").unwrap_or_default();
    }
    writeln!(text, "not run {missing}").unwrap_or_default();
    let share = match judged {
        0 => String::new(),
        _ => format!(" ({:.2}%)", counts[0] as f64 * 100.0 / judged as f64),
    };
    writeln!(
        text,
        "{} of {judged} crates build as under Cargo{share}. The count leaves out `cargo`, `prerequisite`, and each crate \
         that did not run.",
        counts[0]
    )
    .unwrap_or_default();
    match (missing, holds) {
        (0, true) => writeln!(text, "The floor of {FLOOR}% holds."),
        (0, false) => writeln!(text, "The floor of {FLOOR}% does not hold."),
        (missing, _) => writeln!(
            text,
            "The floor of {FLOOR}% is not proved: {missing} crates did not run."
        ),
    }
    .unwrap_or_default();
    (text, holds)
}

/// The time of [`LIST`] and each crate of it, in its order.
fn read_list() -> Result<(String, Vec<(String, Version)>), String> {
    let path = root().join(LIST);
    let text =
        fs::read_to_string(&path).map_err(|error| format!("{LIST}: {error}. `cargo xtask compat list` writes it"))?;
    let (mut published, mut crates) = (None, Vec::new());
    for (at, line) in text.lines().enumerate().filter(|(_, line)| !line.starts_with('#')) {
        match line.split(' ').collect::<Vec<_>>()[..] {
            ["published", "=", time] if Datetime::parse(time).is_some() => published = Some(time.to_owned()),
            [name, version] => crates.push(entry(name, version)?),
            _ => {
                return Err(format!(
                    "{LIST}:{}: the line is not `published = <time>` or `<name> <version>`",
                    at + 1
                ));
            }
        }
    }
    let published = published.ok_or_else(|| format!("{LIST} has no line `published = <time>`"))?;
    Ok((published, crates))
}

/// A crate of a list: its name and its version. A name holds only ASCII letters, digits, `-`, and `_`, so it makes a
/// safe path and URL.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && (name.bytes()).all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn entry(name: &str, version: &str) -> Result<(String, Version), String> {
    match Version::parse(version) {
        Ok(version) if valid_name(name) => Ok((name.to_owned(), version)),
        _ => Err(format!("`{name} {version}` is no crate of crates.io")),
    }
}

/// A count above 0.
fn number<T: std::str::FromStr + PartialOrd + Default>(text: &str) -> Result<T, String> {
    (text.parse().ok())
        .filter(|value| *value > T::default())
        .ok_or_else(|| format!("`{text}` is no count above 0"))
}

/// GETs `url` through the client of subrosa, and gives each chunk of its body to `take`. A status other than 200 fails.
pub(crate) async fn get(net: &Net, url: &str, mut take: impl FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
    let mut response = net.fetch(Request {
        method: Method::Get,
        url: url.to_owned(),
        class: Class::Download,
        fields: Vec::new(),
        body: None,
    });
    while let Some(part) = response.next().await.map_err(|error| format!("{url}: {error:?}"))? {
        match part {
            Part::Head { status: 200, .. } => {}
            Part::Head { status, .. } => return Err(format!("{url}: status {status}")),
            Part::Body(bytes) => take(&bytes)?,
        }
    }
    Ok(())
}

/// The body of `url`, of at most [`BODY`] bytes.
async fn body(net: &Net, url: &str) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    get(net, url, |bytes| {
        if body.len() + bytes.len() > BODY {
            return Err(format!("{url}: the body holds more than {BODY} bytes"));
        }
        body.extend_from_slice(bytes);
        Ok(())
    })
    .await?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    /// Contract (`CONTRIBUTING.md`, compare public projects): the report counts each selected project one time, and it
    /// fails when a project or its evidence is missing. Catches a comparison that reads as complete after a lost batch.
    #[test]
    fn a_comparison_accounts_for_each_project() -> Result<(), String> {
        crate::run::step("check the comparison programs", &mut super::python("test_projects.py"))
    }
}
