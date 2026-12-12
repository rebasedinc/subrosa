//! `cargo xtask lab hero [VIEW...]`: the views of the homepage card on this host, with one run of each tool
//! (owner, 2026-12-08). The views are `worktrees` (ripgrep), `parallel` (Tokio), `tests` (rustls), and `correctness`
//! (the stale-reuse corpus of `lab stale`). With no view, all four run. The fifth view, CI, runs on fresh GitHub
//! runners in the public repository `rebasedinc/subrosa-bench`.
//!
//! Each view rotates the order of its tools by the minute of its start, and checks the output of each tool. The output
//! of each command goes to the log directory of the view. Each view appends one record to
//! `benchmarks/raw/<host>/hero.jsonl` for the benchmark records of the website. Its member `raw`
//! holds each sample in run order, the tool order, the versions, the settings, each check, and the log directory. A
//! failed check of subrosa clears `verified`. A failed check of a base tool names that tool in `raw.invalid`. The
//! correctness view measures no time: its record counts the wrong results and the stopped builds of each setup.
//! `benchmarks/hero/README.md` gives the commands and the steps to publish benchmark records.

use std::{
    collections::BTreeMap,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use subrosa::{
    format::json::Writer,
    sys::process::{self, ProcessSpec, Status},
};

use super::{
    BUILD, Cost, Json, Sccache, Summary, WORKTREE_RUN, bench, cargo_binary, cargo_command, clients, compiled,
    completed, mbx_command, named, nanoseconds, revision, scratch, spec, sr_command, sr_toolchain, stale, step,
    worktree_patch, write,
};
use crate::run;

/// The views of this host and their pinned projects. The CI view is not here: it runs on GitHub runners.
const VIEWS: [(&str, &str); 3] = [
    ("worktrees", "ripgrep"),
    ("parallel", "tokio"),
    ("tests", "rustls-0.23.48"),
];

/// The setups of the correctness view, in the order of the card.
const CORRECTNESS: [&str; 6] = ["subrosa", "cargo", "sccache", "kache", "mitts", "mbx"];

/// The worktrees of each tool in the parallel view, each with its own edit.
const CLIENTS: usize = 5;

/// The rustls test inventory: the `rustls` package with the ring provider, its unit tests, its integration tests, and
/// its doctests. The dev-dependency `rcgen` also builds aws-lc-rs, which no selected test uses as its provider.
const RUSTLS: [&str; 5] = [
    "-p",
    "rustls",
    "--no-default-features",
    "--features",
    "ring,std,tls12,logging",
];

/// The localized edit of the test view: one new test in the test file of one integration test target.
const RUSTLS_EDIT: (&str, &str) = (
    "rustls/tests/server_cert_verifier.rs",
    "\n#[test]\nfn subrosa_lab_edit() {\n    assert_eq!(2 + 2, 4);\n}\n",
);

/// The input of the invalidation check: the first byte of this ClientHello becomes an alert record (21), so the two
/// tests that read it, which passed before, must fail.
const RUSTLS_INPUT: &str = "rustls/tests/data/bug2227-clienthello.bin";
const RUSTLS_INVALIDATED: [&str; 2] = ["large_client_hello", "large_client_hello_acceptor"];

pub(super) fn run(views: &[&str], summary: &mut Summary) -> Result<(), String> {
    let views: Vec<&str> = if views.is_empty() {
        (VIEWS.iter().map(|&(view, _)| view)).chain(["correctness"]).collect()
    } else {
        views.to_vec()
    };
    let source = revision()?;
    let sr = super::sr(summary)?;
    for name in views {
        if name == "correctness" {
            correctness(summary, &source)?;
            continue;
        }
        let &(name, project) = (VIEWS.iter()).find(|&&(view, _)| view == name).ok_or_else(|| {
            format!("lab hero takes the views worktrees, parallel, tests, and correctness, not {name}")
        })?;
        let view = View::new(name, project, &sr, summary)?;
        let mut out = Out::default();
        // Other work on the host slows each tool. The load before the view shows it. Windows has no `uptime`.
        if let Ok(load) = run::output(&mut Command::new("uptime")) {
            out.settings.push(("load before the view", load.trim().to_owned()));
        }
        match name {
            "worktrees" => worktrees(&view, &mut out, summary)?,
            "parallel" => parallel(&view, &mut out, summary)?,
            _ => tests(&view, &mut out, summary)?,
        }
        out.record(&view, summary, &source)?;
    }
    Ok(())
}

/// An override can name any binary. A checkout that moved during the run cannot identify the measured binary.
fn same_build(source: &str) -> Result<bool, String> {
    Ok(std::env::var_os("SUBROSA_BENCH_SR").is_none() && source == revision()?)
}

/// One view on this host: its project, its compilers, its tool order, and its log directory.
struct View {
    name: &'static str,
    project: &'static str,
    dir: PathBuf,
    toolchain: String,
    cargo: PathBuf,
    compiler: Vec<String>,
    sr: PathBuf,
    logs: PathBuf,
    order: Vec<&'static str>,
}

/// One measured run: the tool, the step, the cost, and its counts.
type Sample = (&'static str, &'static str, Cost, Vec<(&'static str, u64)>);

/// What a view measured and checked.
#[derive(Default)]
struct Out {
    /// Each measured run in run order.
    samples: Vec<Sample>,
    /// The headline sample of each tool, in seconds.
    medians: BTreeMap<&'static str, f64>,
    /// The supporting metrics of subrosa.
    supporting: Vec<(&'static str, f64)>,
    /// Each check of an output, and whether it passed.
    checks: Vec<(&'static str, String, bool)>,
    settings: Vec<(&'static str, String)>,
}

impl View {
    fn new(name: &'static str, project: &'static str, sr: &Path, summary: &mut Summary) -> Result<Self, String> {
        let toolchain = run::pinned_toolchain()?.channel;
        let cargo = cargo_binary(&toolchain)?;
        summary.version("cargo", &cargo)?;
        let dir = bench::checkout(project)?;
        let compiler = sr_toolchain(&cargo, &bench::project_toolchain(&dir)?);
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?;
        let logs = bench::baseline_dir()?.join(format!("hero-{name}-{}", started.as_secs()));
        fs::create_dir_all(&logs).map_err(named(&logs))?;
        let tools: &[&'static str] = match name {
            "worktrees" => &["subrosa", "cargo", "sccache", "kache", "mbx", "mitts"],
            "parallel" => &["subrosa", "cargo-isolated", "cargo-shared", "mitts", "mbx"],
            _ => &["subrosa", "cargo-test", "nextest", "kache-nextest"],
        };
        // One run gives one order. The minute of the start rotates it across views and hosts.
        let offset = usize::try_from(started.as_secs() / 60 % tools.len() as u64).unwrap_or_default();
        let order = (0..tools.len()).map(|at| tools[(offset + at) % tools.len()]).collect();
        println!("{name}: {project} at {}, order {order:?}", dir.display());
        Ok(Self {
            name,
            project,
            dir,
            toolchain,
            cargo,
            compiler,
            sr: sr.to_owned(),
            logs,
            order,
        })
    }

    /// The command of `tool` that runs the Cargo arguments `args` in `tree` with the state of `trial`.
    fn command(&self, tool: &str, (trial, tree): (&Path, &Path), args: &[&str], tools: &Tools) -> Command {
        let mut command = match tool {
            "subrosa" => sr_command(&self.sr, tree, (&trial.join("store"), &self.compiler), args),
            "mbx" => mbx_command(&tools.mbx, (&self.cargo, &self.toolchain), (tree, trial), args),
            "mitts" => {
                let mut command = cargo_command(&tools.mitts, &self.toolchain, tree, &trial.join("home"), args);
                // Equal work: the units of the workspace serve each worktree, as in subrosa.
                command
                    .env("MITTS_CACHE_DIR", trial.join("cache/mitts"))
                    .env("MITTS_SHARE_WORKSPACE_CRATES", "1");
                command
            }
            _ => {
                let mut command = cargo_command(&self.cargo, &self.toolchain, tree, &trial.join("home"), args);
                if tool == "cargo-shared" {
                    command.env("CARGO_TARGET_DIR", trial.join("target"));
                }
                if tool.starts_with("kache") {
                    // Executable caching is on for each host. Kache leaves it off by default on Windows only.
                    command
                        .env("RUSTC_WRAPPER", &tools.kache)
                        .env("KACHE_CACHE_DIR", trial.join("kache"))
                        .env("KACHE_RUNTIME_DIR", trial.join("kache-run"))
                        .env("KACHE_CONFIG", trial.join("kache.toml"))
                        .env("KACHE_CACHE_EXECUTABLES", "1");
                }
                command
            }
        };
        if cfg!(windows) && self.name == "tests" {
            command.env("AWS_LC_SYS_PREBUILT_NASM", "1");
        }
        command
    }

    /// The command `program args` with the environment of `tool` in `trial`.
    fn with_env(&self, tool: &str, trial: &Path, (program, args): (&Path, &[&str]), tools: &Tools) -> Command {
        let settings = self.command(tool, (trial, trial), &[], tools);
        let mut command = Command::new(program);
        command.args(args).current_dir(trial);
        for (name, value) in settings.get_envs() {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command
    }

    /// Runs `command` once, keeps both streams in the log `label`, and gives the cost, the exit status, and the text.
    fn logged(&self, label: &str, command: &Command) -> Result<(Cost, Status, String), String> {
        let (cost, status, out, err) = completed(&ProcessSpec {
            stdout: true,
            deadline: Some(BUILD),
            ..spec(command)
        })?;
        let text = format!("{out}{err}");
        write(
            self.logs.join(format!("{label}.log")),
            format!("$ {command:?}\n{status:?}\n{text}"),
        )?;
        Ok((cost, status, text))
    }

    /// Runs `command` as [`Self::logged`] does. A failure is an error.
    fn passed(&self, label: &str, command: &Command) -> Result<(Cost, String), String> {
        let (cost, status, text) = self.logged(label, command)?;
        if status != Status::Exited(0) {
            return Err(format!("{label}: {}\n{}", status.ended(Some(BUILD)), run::tail(&text)));
        }
        Ok((cost, text))
    }

    /// Runs `commands` at once as one workload ([`clients`]), and keeps the streams of each client in its own log. A
    /// failed client is an error.
    fn clients(&self, label: &str, commands: &[Command]) -> Result<(Cost, Vec<String>), String> {
        let (cost, results) = clients(commands)?;
        let mut texts = Vec::new();
        for (index, (status, text)) in results.into_iter().enumerate() {
            write(self.logs.join(format!("{label}-{}.log", index + 1)), &text)?;
            if status != Status::Exited(0) {
                return Err(format!(
                    "{label} client {}: {}\n{}",
                    index + 1,
                    status.ended(Some(BUILD)),
                    run::tail(&text)
                ));
            }
            texts.push(text);
        }
        Ok((cost, texts))
    }

    /// Stops the Kache daemon that the commands of `trial` started, so the next trial starts with none.
    fn stop_kache(&self, tools: &Tools, trial: &Path) -> Result<(), String> {
        let (_, status, text) = self.logged(
            "kache-daemon-stop",
            &self.with_env("kache", trial, (&tools.kache, &["daemon", "stop"]), tools),
        )?;
        // A trial whose commands started no daemon has none to stop, which is no fault.
        if status != Status::Exited(0) {
            println!("kache daemon stop: {}", text.trim());
        }
        Ok(())
    }
}

impl Out {
    fn sample(
        &mut self,
        view: &View,
        (tool, step): (&'static str, &'static str),
        cost: Cost,
        counts: Vec<(&'static str, u64)>,
    ) {
        println!("{} {tool} {step}: {:.3} s {counts:?}", view.name, cost.wall);
        self.samples.push((tool, step, cost, counts));
    }

    fn check(&mut self, view: &View, tool: &'static str, what: String, passed: bool) {
        println!(
            "{} {tool} check: {what}: {}",
            view.name,
            if passed { "passed" } else { "FAILED" }
        );
        self.checks.push((tool, what, passed));
    }

    /// Appends the record of `view` to `hero.jsonl` of this host.
    fn record(&self, view: &View, summary: &Summary, revision: &str) -> Result<(), String> {
        let failed = |tool: &str| (self.checks.iter()).any(|(name, _, passed)| *name == tool && !passed);
        let verified = !revision.ends_with("-dirty")
            && same_build(revision)?
            && !failed("subrosa")
            && self.medians.len() == view.order.len();
        let platform = platform()?;
        let rev = (bench::CORPUS.iter())
            .find(|project| project.name == view.project)
            .ok_or("no pinned revision")?
            .rev;
        let mut w = Writer::new();
        w.object_start();
        for (key, value) in [
            ("workflow", view.name),
            ("platform", platform),
            ("projectRevision", rev),
            ("subrosaRevision", revision.trim_end_matches("-dirty")),
        ] {
            w.key(key);
            w.string(value);
        }
        w.key("trials");
        w.u64(1);
        w.key("verified");
        w.bool(verified);
        w.key("reproduce");
        w.string(&format!("benchmarks/hero/README.md#{}", view.name));
        w.key("mediansMs");
        w.object_start();
        for (tool, seconds) in &self.medians {
            w.key(tool);
            // The website takes positive whole milliseconds.
            w.u64((nanoseconds(*seconds) / 1_000_000).max(1));
        }
        w.object_end();
        w.key("supporting");
        w.object_start();
        for (metric, value) in &self.supporting {
            w.key(metric);
            w.f64((value * 10.0).round() / 10.0)
                .map_err(|error| error.to_string())?;
        }
        w.object_end();
        w.key("raw");
        w.object_start();
        stamp(&mut w)?;
        w.key("order");
        w.strings(&view.order.iter().map(|tool| (*tool).to_owned()).collect::<Vec<_>>());
        w.key("invalid");
        let invalid: Vec<String> = (view.order.iter())
            .filter(|tool| failed(tool))
            .map(|tool| (*tool).to_owned())
            .collect();
        w.strings(&invalid);
        w.key("samples");
        w.array_start();
        for (tool, step, cost, counts) in &self.samples {
            w.object_start();
            w.key("tool");
            w.string(tool);
            w.key("step");
            w.string(step);
            cost.write_fields(&mut w);
            for (name, count) in counts {
                w.key(name);
                w.u64(*count);
            }
            w.object_end();
        }
        w.array_end();
        w.key("checks");
        w.array_start();
        for (tool, what, passed) in &self.checks {
            w.object_start();
            w.key("tool");
            w.string(tool);
            w.key("check");
            w.string(what);
            w.key("passed");
            w.bool(*passed);
            w.object_end();
        }
        w.array_end();
        w.key("settings");
        w.object_start();
        for (name, value) in &self.settings {
            w.key(name);
            w.string(value);
        }
        w.object_end();
        versions(&mut w, summary);
        w.key("logs");
        w.string(&view.logs.display().to_string());
        w.object_end();
        w.object_end();
        let path = append(&w.finish())?;
        println!(
            "{}: medians {:?}, verified {verified}, invalid {invalid:?}, record in {}",
            view.name,
            self.medians,
            path.display()
        );
        Ok(())
    }
}

/// The platform of this host in the records of the card.
fn platform() -> Result<&'static str, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok("macos-arm64"),
        ("linux", "x86_64") => Ok("linux-x64"),
        ("linux", "aarch64") => Ok("linux-arm64"),
        ("windows", "x86_64") => Ok("windows-x64"),
        (os, arch) => Err(format!("the homepage card has no platform {os} {arch}")),
    }
}

/// Writes the time and the host of a record into its `raw` member.
fn stamp(w: &mut Writer) -> Result<(), String> {
    w.key("unix_seconds");
    w.u64(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_secs(),
    );
    w.key("host");
    w.string(&bench::baseline_dir()?.file_name().unwrap_or_default().to_string_lossy());
    Ok(())
}

/// Writes the version of each tool of `summary` into the `raw` member of a record.
fn versions(w: &mut Writer, summary: &Summary) {
    w.key("versions");
    w.object_start();
    for (role, line) in &summary.versions {
        w.key(role);
        w.string(line);
    }
    for (role, digest) in &summary.binaries {
        w.key(&format!("{role} BLAKE3"));
        w.string(&digest.to_string());
    }
    w.object_end();
}

/// Appends `record` to `hero.jsonl` of this host, and gives the path of that file.
fn append(record: &str) -> Result<PathBuf, String> {
    let path = bench::baseline_dir()?.join("hero.jsonl");
    let mut file = (fs::OpenOptions::new().create(true).append(true))
        .open(&path)
        .map_err(named(&path))?;
    writeln!(file, "{record}").map_err(named(&path))?;
    Ok(path)
}

/// The executables of the base tools that a view needs.
struct Tools {
    sccache: PathBuf,
    kache: PathBuf,
    mbx: PathBuf,
    mitts: PathBuf,
    nextest: PathBuf,
}

impl Tools {
    /// Finds each tool on the `PATH` that `wanted` names, and records its version.
    fn find(wanted: &[&'static str], summary: &mut Summary) -> Result<Self, String> {
        let mut paths = BTreeMap::new();
        for &role in wanted {
            let path = process::found(role).ok_or_else(|| format!("lab hero needs {role} on the PATH"))?;
            summary.version(role, &path)?;
            paths.insert(role, path);
        }
        let mut take = |role| paths.remove(role).unwrap_or_default();
        Ok(Self {
            sccache: take("sccache"),
            kache: take("kache"),
            mbx: take("mbx"),
            mitts: take("mitts"),
            nextest: take("cargo-nextest"),
        })
    }
}

/// The new worktree view: each tool builds worktree A, which fills its cache, then the same commit in worktree B with an
/// empty `target/`. The time of B is the headline. A pinned edit in B then gives the first-edit time. The `rg` of B must
/// search with its own source before and after the edit.
fn worktrees(view: &View, out: &mut Out, summary: &mut Summary) -> Result<(), String> {
    let tools = Tools::find(&["sccache", "kache", "mbx", "mitts"], summary)?;
    out.settings
        .push(("kache executables", "cached (KACHE_CACHE_EXECUTABLES=1)".to_owned()));
    bench::trial_worktrees(&view.dir, 2 * view.order.len(), true, |trees| {
        for (slot, &tool) in view.order.iter().enumerate() {
            let (a, b) = (&trees[2 * slot], &trees[2 * slot + 1]);
            let mut trial = scratch(&format!("hero-worktrees-{tool}"))?;
            let at: &Path = &trial;
            write(at.join("kache.toml"), "")?;
            let server = (tool == "sccache")
                .then(|| Sccache::start(&tools.sccache, at))
                .transpose()?;
            let command = |tree: &Path, args: &[&str]| {
                let mut command = view.command(tool, (at, tree), args, &tools);
                if let Some(server) = &server {
                    server.wrap(&mut command);
                }
                command
            };
            let build: &[&str] = if tool == "subrosa" {
                &["--format", "json", "build", "--locked", "--workspace"]
            } else {
                &["build", "--locked", "--workspace"]
            };
            let search: Vec<&str> = if tool == "subrosa" {
                [&["--offline", "run", "--locked"][..], WORKTREE_RUN].concat()
            } else {
                [&["run", "--locked", "--offline"][..], WORKTREE_RUN].concat()
            };
            for tree in [a, b] {
                write(tree.join("upgrade-input.txt"), "needle lower\n")?;
                if tool == "subrosa" {
                    step("import ripgrep", &mut command(tree, &["import"]))?;
                }
            }
            let (warm, text) = view.passed(&format!("{tool}-a-build"), &command(a, build))?;
            out.sample(
                view,
                (tool, "worktree A build"),
                warm,
                vec![("compiled", compiled(&text))],
            );
            let (cost, text) = view.passed(&format!("{tool}-b-build"), &command(b, build))?;
            out.sample(
                view,
                (tool, "worktree B build"),
                cost,
                vec![("compiled", compiled(&text))],
            );
            out.medians.insert(tool, cost.wall);
            if let Some(server) = &server {
                out.settings.push(("sccache counts after B", server.counts()?));
            }
            if tool == "kache" {
                let stats = view.with_env(tool, at, (&tools.kache, &["stats"]), &tools);
                let (_, _, text) = view.logged("kache-stats", &stats)?;
                out.settings.push(("kache stats after B", text.trim().to_owned()));
            }
            let (_, text) = view.passed(&format!("{tool}-b-search"), &command(b, &search))?;
            out.check(
                view,
                tool,
                "rg of B before the edit".to_owned(),
                text.contains("1 matched lines"),
            );
            worktree_patch(b, "ripgrep-leaf.patch", false)?;
            let (edit, text) = view.passed(&format!("{tool}-b-edit"), &command(b, build))?;
            out.sample(
                view,
                (tool, "first edit in B"),
                edit,
                vec![("compiled", compiled(&text))],
            );
            let (_, text) = view.passed(&format!("{tool}-b-search-edited"), &command(b, &search))?;
            out.check(
                view,
                tool,
                "rg of B after the edit".to_owned(),
                text.contains("1 lines with matches"),
            );
            if tool == "subrosa" {
                out.supporting = vec![
                    ("cpuMs", cost.cpu.unwrap_or_default() * 1e3),
                    ("memoryMiB", cost.memory.peak as f64 / f64::from(1 << 20)),
                    ("firstEditMs", edit.wall * 1e3),
                ];
            }
            if let Some(server) = server {
                server.stop()?;
            }
            if tool == "kache" {
                view.stop_kache(&tools, at)?;
            }
            trial.keep = false;
        }
        Ok(())
    })
}

/// The parallel view: five worktrees of each tool, each with its own edit of the Tokio library, build at once. The
/// time until all five finish is the headline. Each build must report the warning of its own edit and of no other. A
/// build that reports the warning of another edit reused the output of another worktree.
fn parallel(view: &View, out: &mut Out, summary: &mut Summary) -> Result<(), String> {
    let tools = Tools::find(&["mitts", "mbx"], summary)?;
    let library = "tokio/src/lib.rs";
    out.settings
        .push(("build", "build --locked --workspace, five clients at once".to_owned()));
    bench::trial_worktrees(&view.dir, CLIENTS * view.order.len(), true, |trees| {
        for (slot, &tool) in view.order.iter().enumerate() {
            let group = &trees[CLIENTS * slot..CLIENTS * (slot + 1)];
            let mut trial = scratch(&format!("hero-parallel-{tool}"))?;
            let at: &Path = &trial;
            for (index, tree) in group.iter().enumerate() {
                let path = tree.join(library);
                let mut file = fs::OpenOptions::new().append(true).open(&path).map_err(named(&path))?;
                write!(
                    file,
                    "\n#[warn(unused_variables)]\nconst _: () = {{ let subrosa_lab_edit_{n} = (); }};\n",
                    n = index + 1
                )
                .map_err(named(&path))?;
                if tool == "subrosa" {
                    step("import Tokio", &mut view.command(tool, (at, tree), &["import"], &tools))?;
                }
            }
            let args = ["build", "--locked", "--workspace"];
            let commands: Vec<_> = (group.iter())
                .map(|tree| view.command(tool, (at, tree), &args, &tools))
                .collect();
            let (cost, texts) = view.clients(&format!("{tool}-build"), &commands)?;
            for (index, text) in texts.iter().enumerate() {
                let shown: Vec<usize> = (1..=CLIENTS)
                    .filter(|n| text.contains(&format!("`subrosa_lab_edit_{n}`")))
                    .collect();
                out.check(
                    view,
                    tool,
                    format!("worktree {} reports the warnings of the edits {shown:?}", index + 1),
                    shown == [index + 1],
                );
            }
            let mut paths: Vec<PathBuf> = group.iter().map(|tree| tree.join("target")).collect();
            paths.extend([at.join("store"), at.join("target"), at.join("cache")]);
            let size = subrosa::store::footprint(&paths).map_err(|error| error.to_string())?;
            out.sample(
                view,
                (tool, "five builds at once"),
                cost,
                vec![("allocated_bytes", size.allocated), ("physical_bytes", size.physical)],
            );
            out.medians.insert(tool, cost.wall);
            if tool == "subrosa" {
                out.supporting = vec![
                    ("cpuMs", cost.cpu.unwrap_or_default() * 1e3),
                    ("memoryMiB", cost.memory.peak as f64 / f64::from(1 << 20)),
                    ("diskMiB", size.physical as f64 / f64::from(1 << 20)),
                ];
            }
            trial.keep = false;
        }
        Ok(())
    })
}

/// The correctness view: each setup builds each case of the stale-reuse corpus, an input that the build does not
/// declare changes, and the setup builds again ([`stale::run`]). The record counts the wrong results of each setup.
fn correctness(summary: &mut Summary, source: &str) -> Result<(), String> {
    let (cases, counts) = stale::run(summary)?;
    let record = correctness_record((cases, &counts), (platform()?, source, same_build(source)?), |w| {
        stamp(w)?;
        versions(w, summary);
        Ok(())
    })?;
    println!("correctness: record in {}", append(&record)?.display());
    Ok(())
}

/// The record of the correctness view for the website: the count of the cases, then the wrong results and the stopped
/// builds of each setup of the card ([`CORRECTNESS`]). A stopped build is a build that the setup failed, which is no
/// wrong result. `raw` writes the members of `raw`. A tool of `counts` that the card does not show has no member.
fn correctness_record(
    (cases, counts): (usize, &[stale::Count]),
    (platform, revision, same_build): (&str, &str, bool),
    raw: impl FnOnce(&mut Writer) -> Result<(), String>,
) -> Result<String, String> {
    let shown = (CORRECTNESS.iter())
        .map(|&setup| {
            (counts.iter().copied().find(|count| count.tool == setup))
                .ok_or_else(|| format!("lab hero correctness needs {setup} on the PATH"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut w = Writer::new();
    w.object_start();
    for (key, value) in [
        ("workflow", "correctness"),
        ("platform", platform),
        ("subrosaRevision", revision.trim_end_matches("-dirty")),
    ] {
        w.key(key);
        w.string(value);
    }
    w.key("trials");
    w.u64(1);
    w.key("verified");
    w.bool(same_build && !revision.ends_with("-dirty"));
    w.key("reproduce");
    w.string("benchmarks/hero/README.md#correctness");
    w.key("cases");
    w.u64(cases as u64);
    w.key("wrongResults");
    w.object_start();
    for count in &shown {
        w.key(count.tool);
        w.u64(count.wrong as u64);
    }
    w.object_end();
    w.key("stoppedBuilds");
    w.object_start();
    for count in &shown {
        w.key(count.tool);
        w.u64(count.failed as u64);
    }
    w.object_end();
    w.key("raw");
    w.object_start();
    raw(&mut w)?;
    w.object_end();
    w.object_end();
    Ok(w.finish())
}

/// The outcome of each case of a test run, by its name, and the counts of the cases that ran and of the passes that
/// subrosa reused. It reads the records of `sr --format json test`, the lines of libtest that Cargo prints, and the
/// lines of Nextest. A name can repeat across targets, so each name maps to its outcomes in order.
pub(super) fn cases(text: &str) -> (BTreeMap<String, Vec<String>>, u64, u64) {
    let (mut all, mut ran, mut reused) = (BTreeMap::<String, Vec<String>>::new(), 0, 0);
    for line in text.lines() {
        if let Ok(record) = Json::parse(line)
            && record.get("type").text() == "case"
        {
            let outcome = record.get("outcome").text().to_owned();
            if outcome == "reused" || !record.get("reused").is_null() {
                reused += 1;
            } else if !matches!(outcome.as_str(), "ignored" | "filtered" | "unstarted") {
                ran += 1;
            }
            all.entry(record.get("name").text().to_owned())
                .or_default()
                .push(outcome);
            continue;
        }
        let line = line.trim();
        // libtest: `test <name> ... ok`. Nextest: `PASS [   0.012s] rustls::api <name>`.
        if let Some(rest) = line.strip_prefix("test ")
            && let Some((name, outcome)) = rest.rsplit_once(" ... ")
        {
            ran += u64::from(outcome != "ignored");
            all.entry(name.to_owned()).or_default().push(outcome.to_owned());
        } else if let Some((outcome, rest)) = line.split_once(" [")
            && matches!(outcome, "PASS" | "FAIL")
            && let Some((_, id)) = rest.split_once("] ")
            && let Some((_, name)) = id.split_once(' ')
        {
            ran += 1;
            all.entry(name.to_owned()).or_default().push(outcome.to_owned());
        }
    }
    (all, ran, reused)
}

/// The test view: each tool runs the rustls inventory ([`RUSTLS`]), then validates the localized edit
/// ([`RUSTLS_EDIT`]), which is the headline. Then subrosa runs with `--verify-reuse`, which runs each reused pass
/// again, and its outcomes must match the fresh outcomes of `cargo test` case by case. Last, a changed input of two
/// reused passes must make them fail ([`RUSTLS_INPUT`]).
fn tests(view: &View, out: &mut Out, summary: &mut Summary) -> Result<(), String> {
    let tools = Tools::find(&["cargo-nextest", "kache"], summary)?;
    out.settings.push(("inventory", RUSTLS.join(" ")));
    out.settings.push((
        "doctests",
        "subrosa and cargo test run them. Nextest runs none, so its arms add cargo test --doc.".to_owned(),
    ));
    let (mut fresh, mut ours) = (BTreeMap::new(), BTreeMap::new());
    bench::trial_worktrees(&view.dir, view.order.len(), true, |trees| {
        for (&tool, tree) in view.order.iter().zip(trees) {
            let mut trial = scratch(&format!("hero-tests-{tool}"))?;
            let at: &Path = &trial;
            write(at.join("kache.toml"), "")?;
            let sr_test = |extra: &[&str]| {
                let args = [&["--format", "json", "test", "--locked"][..], extra, &RUSTLS].concat();
                view.command(tool, (at, tree), &args, &tools)
            };
            let suite = |label: &str| -> Result<(Cost, String), String> {
                match tool {
                    "subrosa" => view.passed(label, &sr_test(&[])),
                    "cargo-test" => {
                        let args = [&["test", "--locked", "--no-fail-fast"][..], &RUSTLS].concat();
                        view.passed(label, &view.command(tool, (at, tree), &args, &tools))
                    }
                    _ => {
                        let wrapped = if tool == "kache-nextest" { "kache" } else { "cargo" };
                        let args = [&["nextest", "run", "--locked", "--no-fail-fast"][..], &RUSTLS].concat();
                        let mut nextest = view.with_env(wrapped, at, (&tools.nextest, &args), &tools);
                        nextest.current_dir(tree).env("CARGO", &view.cargo);
                        let (tests, first) = view.passed(&format!("{label}-nextest"), &nextest)?;
                        let doc = [&["test", "--locked", "--doc"][..], &RUSTLS].concat();
                        let (docs, second) = view.passed(
                            &format!("{label}-doc"),
                            &view.command(wrapped, (at, tree), &doc, &tools),
                        )?;
                        Ok((tests.then(docs), first + &second))
                    }
                }
            };
            if tool == "subrosa" {
                step(
                    "import rustls",
                    &mut view.command(tool, (at, tree), &["import"], &tools),
                )?;
            }
            let (cost, text) = suite(&format!("{tool}-suite"))?;
            let (_, executed, _) = cases(&text);
            let counts = vec![("tests", executed), ("compiled", compiled(&text))];
            out.sample(view, (tool, "full suite"), cost, counts);
            let (file, edit) = RUSTLS_EDIT;
            let path = tree.join(file);
            let mut handle = fs::OpenOptions::new().append(true).open(&path).map_err(named(&path))?;
            handle.write_all(edit.as_bytes()).map_err(named(&path))?;
            drop(handle);
            let (cost, text) = suite(&format!("{tool}-validation"))?;
            let (outcomes, executed, reused) = cases(&text);
            let invocations = compiled(&text);
            let counts = vec![("tests", executed), ("reused", reused), ("compiled", invocations)];
            out.sample(view, (tool, "validation after the edit"), cost, counts);
            out.medians.insert(tool, cost.wall);
            match tool {
                "cargo-test" => fresh = outcomes,
                "subrosa" => {
                    ours = outcomes;
                    out.supporting = vec![
                        ("testsExecuted", executed as f64),
                        ("testsReused", reused as f64),
                        ("compilerInvocations", invocations as f64),
                    ];
                    let (_, text) = view.passed("subrosa-verify-reuse", &sr_test(&["--verify-reuse"]))?;
                    let differed = (text.lines())
                        .filter_map(|line| Json::parse(line).ok())
                        .find(|record| record.get("type").text() == "tests")
                        .map(|record| (record.get("verified").number(), record.get("differed").number()));
                    let what = format!("--verify-reuse gives (verified, differed) {differed:?}");
                    out.check(view, tool, what, matches!(differed, Some((_, 0))));
                    let input = tree.join(RUSTLS_INPUT);
                    let original = fs::read(&input).map_err(named(&input))?;
                    let mut changed = original.clone();
                    changed[0] = 21;
                    write(&input, &changed)?;
                    let changed = view.logged("subrosa-invalidation", &sr_test(&[]));
                    write(&input, &original)?;
                    let (outcomes, ..) = cases(&changed?.2);
                    for name in RUSTLS_INVALIDATED {
                        let seen: Vec<&String> = (outcomes.iter())
                            .filter(|(case, _)| case.rsplit("::").next() == Some(name))
                            .flat_map(|(_, outcomes)| outcomes)
                            .collect();
                        let what = format!("{name} after its input changed gives {seen:?}");
                        out.check(
                            view,
                            tool,
                            what,
                            !seen.is_empty() && seen.iter().all(|seen| *seen == "failed"),
                        );
                    }
                }
                _ => {}
            }
            if tool == "kache-nextest" {
                view.stop_kache(&tools, at)?;
            }
            trial.keep = false;
        }
        Ok(())
    })?;
    // The outcomes of subrosa, with its reused passes, against the fresh outcomes of cargo test, case by case.
    let passes = |cases: &BTreeMap<String, Vec<String>>| -> BTreeMap<String, usize> {
        (cases.iter())
            .map(|(name, outcomes)| {
                let passed = (outcomes.iter())
                    .filter(|outcome| matches!(outcome.as_str(), "ok" | "passed" | "reused"))
                    .count();
                (name.clone(), passed)
            })
            .collect()
    };
    let (ours, fresh) = (passes(&ours), passes(&fresh));
    let differ = (ours.keys().chain(fresh.keys()))
        .filter(|name| ours.get(*name) != fresh.get(*name))
        .count();
    let what = format!(
        "{} case names against {} fresh ones of cargo test, {differ} differ",
        ours.len(),
        fresh.len()
    );
    out.check(view, "subrosa", what, differ == 0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{correctness_record, stale::Count};

    /// Contract (`benchmarks/hero/README.md#correctness`): the record of the correctness view gives the website the
    /// count of the cases, then the wrong results and the stopped builds of each setup of the card, and of no other
    /// tool. A dirty revision is not verified. Catches a stopped build that counts as a wrong result, a tool that the
    /// card does not show, a dirty revision that the record calls verified, and a record with a setup missing.
    /// Oracle: the text below, by hand from these counts. `lab stale` gives its tools in this order.
    #[test]
    fn the_correctness_record_counts_wrong_results_and_stopped_builds_apart() {
        let count = |tool, wrong, failed| Count { tool, wrong, failed };
        let counts = [
            count("cargo", 6, 0),
            count("sccache", 6, 0),
            count("kache", 6, 0),
            count("mitts", 6, 0),
            count("mbx", 5, 1),
            count("forge", 6, 0),
            count("subrosa", 0, 2),
        ];
        let revision = "1".repeat(40);
        let record = |counts: &[Count], revision: &str| {
            correctness_record((6, counts), ("linux-x64", revision, true), |_| Ok(()))
        };
        let expected = format!(
            "{{\"workflow\":\"correctness\",\"platform\":\"linux-x64\",\"subrosaRevision\":\"{revision}\",\"trials\":1,\
             \"verified\":true,\"reproduce\":\"benchmarks/hero/README.md#correctness\",\"cases\":6,\
             \"wrongResults\":{{\"subrosa\":0,\"cargo\":6,\"sccache\":6,\"kache\":6,\"mitts\":6,\"mbx\":5}},\
             \"stoppedBuilds\":{{\"subrosa\":2,\"cargo\":0,\"sccache\":0,\"kache\":0,\"mitts\":0,\"mbx\":1}},\"raw\":{{}}}}"
        );
        assert_eq!(record(&counts, &revision), Ok(expected.clone()));
        assert_eq!(
            record(&counts, &format!("{revision}-dirty")),
            Ok(expected.replace("\"verified\":true", "\"verified\":false"))
        );
        assert_eq!(
            record(&counts[..4], &revision),
            Err("lab hero correctness needs subrosa on the PATH".to_owned())
        );
    }
}
