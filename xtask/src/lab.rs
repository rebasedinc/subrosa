//! One plan of comparisons. The observer, hd-lang sequence and registry study are separate controls.

use crate::{
    bench,
    oracle::Json,
    run::{self, named, read, root, step, write},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use subrosa::{
    digest::B3,
    format::json::Writer,
    sys::process::{self, ProcessSpec, Status},
};

mod hd;
mod plan;
mod sample;
mod study;

pub(crate) const BUILD: Duration = Duration::from_secs(2 * 60 * 60);

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let Some((verb, args)) = args.split_first() else {
        return Err(
            "usage: cargo xtask lab run PROJECTS COMPARISONS HOSTS [--plan] [--local] [--against TOOLS]".into(),
        );
    };
    let mut summary = Summary::default();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    match (verb.as_str(), words.as_slice()) {
        ("run", _) => return plan::run(args),
        ("footprint", [_, ..]) => {
            println!("{}", sample::footprint(args)?);
            return Ok(());
        }
        ("sample", _) => return sample::run(args),
        ("trial", [archive]) => {
            let project = bench::CORPUS
                .iter()
                .find(|p| p.name == "ripgrep")
                .ok_or("missing ripgrep pin")?;
            let mut command = crate::compat::python("first_test.py");
            command
                .env("XTASK", std::env::current_exe().map_err(|error| error.to_string())?)
                .env("SUBROSA_BENCH_ARCHIVE", archive)
                .args([project.url, project.rev, subrosa::VERSION]);
            return step("first test before import", run::qualified(&mut command));
        }
        ("machine", []) => {
            print!("{}", bench::host_json());
            return Ok(());
        }
        ("study", args) => {
            let count = match args {
                [] => study::COUNT,
                ["--count", count] => count
                    .parse()
                    .ok()
                    .filter(|n| (1..=study::COUNT).contains(n))
                    .ok_or_else(|| format!("lab study --count takes 1 to {}", study::COUNT))?,
                _ => return Err("usage: cargo xtask lab study [--count N]".into()),
            };
            return study::run(count, &mut summary);
        }
        ("observer", [name]) => observer(name, &sr(&mut summary)?, &mut summary)?,
        ("deep", ["hd-lang"]) => hd::run(&sr(&mut summary)?, &mut summary, None)?,
        ("deep", ["hd-lang", "--from", name]) => hd::run(&sr(&mut summary)?, &mut summary, Some(name))?,
        _ => return Err(format!("unknown lab command or arguments for {verb}")),
    }
    summary.write(&format!("lab {verb} {}", words.join(" ")))
}

fn sr(summary: &mut Summary) -> Result<PathBuf, String> {
    let sr = match std::env::var_os("SUBROSA_BENCH_SR") {
        Some(path) => fs::canonicalize(&path).map_err(named(&path))?,
        None => release_sr()?,
    };
    summary.version("sr", &sr)?;
    Ok(sr)
}

/// The release `sr` of this checkout, built first.
pub(crate) fn release_sr() -> Result<PathBuf, String> {
    step(
        "build the release subrosa",
        &mut run::cargo(&["build", "--quiet", "--locked", "--release", "--bin", "sr"]),
    )?;
    Ok(root()
        .join("target/release")
        .join(format!("sr{}", std::env::consts::EXE_SUFFIX)))
}

/// What one run of a tool cost.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cost {
    /// The wall time, in seconds.
    pub(crate) wall: f64,
    /// The CPU time of the process tree, in seconds, where the tool ran as a process.
    cpu: Option<f64>,
    /// The native source for CPU seconds.
    cpu_counter: &'static str,
    /// The workload peak in the native memory measure of this host.
    pub(crate) memory: process::Memory,
}

/// The device counter before a timed run: the count of the bytes that reached the device. It counts the whole device,
/// so it holds each flushed write of the tool and of each descendant, and each other write of the host in the run.
struct Writes {
    dir: PathBuf,
    bytes: u64,
}

impl Writes {
    fn start(dir: &Path) -> Option<Self> {
        Some(Self {
            bytes: Self::written(dir)?,
            dir: dir.to_path_buf(),
        })
    }

    fn bytes(self) -> Option<u64> {
        Self::written(&self.dir)?.checked_sub(self.bytes)
    }

    /// The sectors that the block device of `dir` wrote, as bytes. Worktrees and temporary stores must share the
    /// device. A memory filesystem has no block device.
    #[cfg(target_os = "linux")]
    fn written(dir: &Path) -> Option<u64> {
        use std::os::unix::fs::MetadataExt;

        let device = fs::metadata(dir).ok()?.dev();
        if device != fs::metadata(std::env::temp_dir()).ok()?.dev() {
            return None;
        }
        // Linux dev_t packs each major and minor number in two parts.
        let major = (device >> 8 & 0xfff) | (device >> 32 & !0xfff);
        let minor = (device & 0xff) | (device >> 12 & !0xff);
        let block = fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")).ok()?;
        // A partition belongs to the disk one level above it.
        let disk = if block.join("partition").is_file() {
            block.parent()?
        } else {
            &block
        };
        let stat = fs::read_to_string(disk.join("stat")).ok()?;
        stat.split_whitespace().nth(6)?.parse::<u64>().ok()?.checked_mul(512)
    }

    /// The sum of `Bytes (Write)` in the statistics of each block storage driver of the Mac, which `ioreg` prints: one
    /// driver for each physical device. An APFS volume has no counter of its own.
    #[cfg(target_os = "macos")]
    fn written(_: &Path) -> Option<u64> {
        let drivers = ["-c", "IOBlockStorageDriver", "-r", "-w", "0", "-d", "1"];
        let output = Command::new("/usr/sbin/ioreg").args(drivers).output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut counts = (text.split("\"Bytes (Write)\"=").skip(1))
            .map(|rest| {
                rest.split(|digit: char| !digit.is_ascii_digit())
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
            .peekable();
        counts.peek()?;
        counts.sum()
    }

    /// The raw value of the counter `Disk Write Bytes/sec` of the physical disks of Windows: the count of the bytes
    /// that each disk wrote.
    #[cfg(windows)]
    fn written(_: &Path) -> Option<u64> {
        let query =
            "(Get-CimInstance Win32_PerfRawData_PerfDisk_PhysicalDisk -Filter \"Name='_Total'\").DiskWriteBytesPersec";
        let output = Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", query])
            .output()
            .ok()?;
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }
}

/// Runs `command` as a child of `sys::process`, which gives the CPU time of its tree on each host, and measures it. A
/// run that passes `deadline` ends its tree. A failure includes the command and its standard error.
pub(crate) fn timed(command: &Command, deadline: Duration) -> Result<Cost, String> {
    ran(command, deadline, false).map(|(cost, ..)| cost)
}

/// Runs `command` as [`timed`] does, and gives its standard error. With `stdout`, it also gives its standard output.
fn ran(command: &Command, deadline: Duration, stdout: bool) -> Result<(Cost, String, String), String> {
    let spec = ProcessSpec {
        deadline: Some(deadline),
        stdout,
        ..spec(command)
    };
    let (cost, status, out, stderr) = completed(&spec)?;
    if status != Status::Exited(0) {
        return Err(command_error(&spec, status, &stderr));
    }
    Ok((cost, out, stderr))
}

/// Keeps each compiler and linker diagnostic for a failed measurement.
fn command_error(spec: &ProcessSpec, status: Status, stderr: &str) -> String {
    format!(
        "{} {:?} in {}: {}\n{stderr}",
        spec.program.display(),
        spec.args,
        spec.dir.display(),
        status.ended(spec.deadline)
    )
}

/// Captures both streams and the cost even when the measured command fails.
pub(crate) fn completed(spec: &ProcessSpec) -> Result<(Cost, Status, String, String), String> {
    let (cost, results) = measured(std::slice::from_ref(spec), true)?;
    let ran = results.into_iter().next().expect("one command has one result");
    let (mut out, mut errors) = (String::new(), Vec::new());
    if spec.stdout {
        ran.stdout
            .reader()
            .and_then(|mut reader| reader.read_to_string(&mut out))
            .map_err(named(&spec.program))?;
    }
    ran.stderr
        .reader()
        .and_then(|mut reader| reader.read_to_end(&mut errors))
        .map_err(named(&spec.program))?;
    let stderr = String::from_utf8_lossy_owned(errors);
    if let Some(at) = spec.args.iter().position(|arg| arg == "--trace")
        && let Some(path) = spec.args.get(at + 1)
    {
        write(Path::new(path).with_extension("stderr"), stderr.as_bytes())?;
    }
    Ok((cost, ran.status, out, stderr))
}

/// Output decoding and reporting start after the last client exits.
fn measured(specs: &[ProcessSpec], collect: bool) -> Result<(Cost, Vec<process::ProcessResult>), String> {
    let first = specs.first().ok_or("a workload needs a client")?;
    let trial = process::measure(specs, collect).map_err(named(&first.program))?;
    Ok((Cost::from_trial(&trial), trial.results))
}

impl Cost {
    fn from_trial(trial: &process::Measurement) -> Self {
        Self {
            wall: trial.wall.as_secs_f64(),
            cpu: trial.cpu.map(|cpu| cpu.as_secs_f64()),
            cpu_counter: trial.cpu_counter,
            // A single startup sample cannot establish the peak of a command shorter than one interval.
            memory: if trial.memory.measure == subrosa::format::admission::Measure::ResidentSample
                && trial.wall < process::SAMPLING
            {
                process::Memory::default()
            } else {
                trial.memory
            },
        }
    }
}

/// `command`, whose program is absolute, as a child of `sys::process`: the environment of this process with the
/// changes of the command.
pub(crate) fn spec(command: &Command) -> ProcessSpec {
    let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => env.insert(name.to_owned(), value.to_owned()),
            None => env.remove(name),
        };
    }
    let program = PathBuf::from(command.get_program());
    let args = command.get_args().map(OsStr::to_owned).collect();
    let dir = (command.get_current_dir()).map_or_else(|| root().to_owned(), Path::to_path_buf);
    ProcessSpec {
        stdout: false,
        ..ProcessSpec::new(program, args, env.into_iter().collect(), dir)
    }
}

/// The `cargo` binary of `toolchain`, not the proxy of rustup, so no proxy start counts against Cargo. rustup installs a
/// toolchain that it lacks first, outside each measure.
pub(crate) fn cargo_binary(toolchain: &str) -> Result<PathBuf, String> {
    run::installed_cargo(toolchain).or_else(|_| {
        bench::install("lab", toolchain)?;
        run::installed_cargo(toolchain)
    })
}

/// A command of the Cargo of `toolchain` in `dir`, with the empty Cargo home `home`.
pub(crate) fn cargo_command(cargo: &Path, toolchain: &str, dir: &Path, home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(cargo);
    command.args(args).current_dir(dir);
    bench::plain_cargo(&mut command, toolchain).env("CARGO_HOME", home);
    command
}

pub(crate) fn sr_command(sr: &Path, dir: &Path, (store, toolchain): (&Path, &[String]), args: &[&str]) -> Command {
    let mut command = Command::new(sr);
    bench::plain(&mut command)
        .env_remove("RUSTUP_TOOLCHAIN")
        // Only Cargo runs a wrapper. `sr` warns of each variable that a build script reads and does not get.
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("SUBROSA_JOBS")
        .env("CARGO_HOME", store.with_added_extension("cargo-home"))
        .arg("--set")
        .arg(format!("store={}", store.display()))
        .args(toolchain)
        .args(args)
        .current_dir(dir);
    command
}

/// Arguments selecting `cargo`'s compiler, where [`cargo_binary`] supplies `cargo` for `toolchain`. Sets
/// `toolchains.<toolchain>` and `toolchains.stable` to its sysroot containing `bin/cargo`. Projects without channels
/// select stable. So both tools compile with one compiler, and no measured run of subrosa installs a toolchain.
pub(crate) fn sr_toolchain(cargo: &Path, toolchain: &str) -> Vec<String> {
    let sysroot = cargo.parent().and_then(Path::parent).unwrap_or(cargo);
    ([toolchain, "stable"].into_iter())
        .flat_map(|name| ["--set".to_owned(), format!("toolchains.{name}={}", sysroot.display())])
        .collect()
}

/// A new empty directory for the work of a measure.
pub(crate) fn scratch(name: &str) -> Result<crate::scratch::Scratch, String> {
    let mut dir = crate::scratch::Scratch::new(name).map_err(|error| error.to_string())?;
    dir.keep = true;
    Ok(dir)
}
/// The costs of the runs of a base tool and of subrosa in one measure.
struct Turns {
    /// The name of the base tool in each line.
    name: &'static str,
    base: Vec<Cost>,
    sr: Vec<Cost>,
}

impl Turns {
    const fn of(name: &'static str) -> Self {
        Self {
            name,
            base: Vec::new(),
            sr: Vec::new(),
        }
    }

    /// Runs turn `index`: each tool once, the base tool first in an even turn.
    fn turn(
        &mut self,
        index: usize,
        base: impl FnOnce() -> Result<Cost, String>,
        sr: impl FnOnce() -> Result<Cost, String>,
    ) -> Result<(), String> {
        if index.is_multiple_of(2) {
            self.base.push(base()?);
            self.sr.push(sr()?);
        } else {
            self.sr.push(sr()?);
            self.base.push(base()?);
        }
        Ok(())
    }

    /// Keeps one turn whose two runs the caller ran.
    fn push(&mut self, base: Cost, sr: Cost) {
        self.base.push(base);
        self.sr.push(sr);
    }
}

/// Completed observations of one lab command.
#[derive(Default)]
struct Summary {
    /// The first line of the `--version` of each tool, by its role.
    versions: BTreeMap<&'static str, String>,
    /// The digest of `sr`, because two builds can have the same version.
    binaries: BTreeMap<&'static str, B3>,
    measures: Vec<Measure>,
    disks: Vec<Disk>,
}

/// One control comparison.
struct Measure {
    what: String,
    base: &'static str,
    turns: Vec<(Cost, Cost)>,
}

/// The bytes of the state of a base tool and of subrosa after a workload: the logical and the allocated bytes of each.
struct Disk {
    what: String,
    base: &'static str,
    bytes: [u64; 4],
}

impl Summary {
    /// The first line of `program --version`, which the records keep as the version of `role`. Cargo starts a plugin
    /// `cargo-<name>` with `<name>` as its first argument, so a plugin takes it here too.
    fn version(&mut self, role: &'static str, program: &Path) -> Result<String, String> {
        let mut command = Command::new(program);
        if let Some(name) = (program.file_stem().and_then(OsStr::to_str)).and_then(|stem| stem.strip_prefix("cargo-")) {
            command.arg(name);
        }
        let text = run::output(command.arg("--version"))?;
        let line = text.lines().next().unwrap_or_default().to_owned();
        println!("{role}: {line}");
        if role == "sr" {
            let mut file = fs::File::open(program).map_err(named(program))?;
            self.binaries.insert(role, B3::read(&mut file).map_err(named(program))?);
        }
        self.versions.insert(role, line.clone());
        Ok(line)
    }

    /// Keeps the measure `what` of `turns`, a published number and no gate.
    fn publish(&mut self, turns: &Turns, what: String) {
        for (base, sr) in turns.base.iter().zip(&turns.sr) {
            println!("{what}, {} {:.6} s, sr {:.6} s", turns.name, base.wall, sr.wall);
        }
        let pairs = turns.base.iter().copied().zip(turns.sr.iter().copied()).collect();
        self.measures.push(Measure {
            what,
            base: turns.name,
            turns: pairs,
        });
    }

    /// Scan the private outputs after the final command. Count hard links and shared APFS extents once.
    fn retained(&mut self, what: String, base: &'static str, paths: [&[PathBuf]; 2]) -> Result<(), String> {
        let [theirs, ours] = paths.map(|paths| {
            for path in paths {
                crate::scratch::wait_for_flushes(path, false).map_err(named(path))?;
            }
            let size = subrosa::store::footprint(paths).map_err(|e| e.to_string())?;
            if size.logical == 0 {
                return Err(format!("no retained files for {what}"));
            }
            Ok((size.logical, size.physical))
        });
        let (theirs, ours) = (theirs?, ours?);
        self.disks.push(Disk {
            what,
            base,
            bytes: [theirs.0, theirs.1, ours.0, ours.1],
        });
        Ok(())
    }

    /// Appends a record of each measure to `benchmarks/raw/<host>/lab.jsonl`, for the separate controls.
    /// Each time is in nanoseconds and each size in bytes, as exact integers.
    fn write(&self, command: &str) -> Result<(), String> {
        if self.measures.is_empty() && self.disks.is_empty() {
            return Ok(());
        }
        let revision = revision()?;
        let head = |w: &mut Writer, kind: &str, what: &str, base: &str| {
            w.object_start();
            for (key, value) in [
                ("type", kind),
                ("command", command),
                ("revision", revision.as_str()),
                ("mode", "control"),
                ("resource_scope", "workload"),
                ("measure", what),
                ("base", base),
            ] {
                w.key(key);
                w.string(value);
            }
            w.key("floor");
            w.null();
            w.key("binaries_blake3");
            w.object_start();
            for (role, digest) in &self.binaries {
                w.key(role);
                w.string(digest.hex().digits(64));
            }
            w.object_end();
            w.key("versions");
            w.object_start();
            for (role, line) in &self.versions {
                w.key(role);
                w.string(line);
            }
            w.object_end();
        };
        let mut out = String::new();
        for measure in &self.measures {
            let mut w = Writer::new();
            head(&mut w, "measure", &measure.what, measure.base);
            w.key("turns");
            w.array_start();
            for (base, sr) in &measure.turns {
                w.object_start();
                for (key, cost) in [("base", base), ("sr", sr)] {
                    w.key(key);
                    w.object_start();
                    cost.write_fields(&mut w);
                    w.object_end();
                }
                w.object_end();
            }
            w.array_end();
            w.object_end();
            out.push_str(&w.finish());
            out.push('\n');
        }
        for disk in &self.disks {
            let mut w = Writer::new();
            head(&mut w, "disk", &disk.what, disk.base);
            for (key, bytes) in ["base_logical", "base_allocated", "sr_logical", "sr_allocated"]
                .into_iter()
                .zip(disk.bytes)
            {
                w.key(key);
                w.u64(bytes);
            }
            w.object_end();
            out.push_str(&w.finish());
            out.push('\n');
        }
        let path = bench::baseline_dir()?.join("lab.jsonl");
        let mut file = (fs::OpenOptions::new().create(true).append(true))
            .open(&path)
            .map_err(named(&path))?;
        file.write_all(out.as_bytes()).map_err(named(&path))?;
        println!("records: {}", path.display());
        Ok(())
    }
}

/// The revision of this checkout, with `-dirty` after it when the checkout has changes. A synchronized dev-machine
/// checkout has source identity and no Git metadata.
fn revision() -> Result<String, String> {
    Ok(
        match (std::env::var("DM_SOURCE_REVISION"), std::env::var("DM_SOURCE_STATE")) {
            (Ok(revision), Ok(state)) if !revision.is_empty() && matches!(state.as_str(), "clean" | "dirty") => {
                if state == "dirty" {
                    format!("{revision}-dirty")
                } else {
                    revision
                }
            }
            _ => run::output(run::git(root()).args(["describe", "--always", "--dirty", "--match", "", "--abbrev=40"]))?
                .trim()
                .to_owned(),
        },
    )
}

/// `seconds` as whole nanoseconds. A cost is a finite time, never negative, so the conversion holds.
fn nanoseconds(seconds: f64) -> u64 {
    Duration::try_from_secs_f64(seconds).map_or(u64::MAX, |time| u64::try_from(time.as_nanos()).unwrap_or(u64::MAX))
}
impl Cost {
    /// Writes the raw CPU, memory, and wall measurements for both paired and individual trials.
    fn write_fields(&self, w: &mut Writer) {
        w.key("wall_ns");
        w.u64(nanoseconds(self.wall));
        w.key("cpu_counter");
        if self.cpu.is_some() {
            w.string(self.cpu_counter);
        } else {
            w.null();
        }
        w.key("cpu_ns");
        match self.cpu {
            Some(cpu) => w.u64(nanoseconds(cpu)),
            None => w.null(),
        }
        w.key("peak_bytes");
        if self.memory.measure == subrosa::format::admission::Measure::Unknown {
            w.null();
        } else {
            w.u64(self.memory.peak);
        }
        w.key("memory");
        let source = match self.memory.measure {
            subrosa::format::admission::Measure::ResidentSample if cfg!(target_os = "macos") => {
                "darwin-physical-footprint-sample"
            }
            subrosa::format::admission::Measure::ResidentSample => "linux-anonymous-shared-swap-sample",
            measure => measure.name(),
        };
        w.string(source);
        if self.memory.measure == subrosa::format::admission::Measure::ResidentSample {
            w.key("sample_interval_ns");
            w.u64(u64::try_from(process::SAMPLING.as_nanos()).expect("the sampling interval fits u64"));
        }
    }

    /// The cost of this run and then of `next`: the sum of the times, and the larger peak.
    fn then(self, next: Self) -> Self {
        Self {
            wall: self.wall + next.wall,
            cpu: if self.cpu_counter == next.cpu_counter {
                self.cpu.zip(next.cpu).map(|(first, second)| first + second)
            } else {
                None
            },
            cpu_counter: self.cpu_counter,
            memory: if self.memory.measure != next.memory.measure {
                process::Memory::default()
            } else if next.memory.peak > self.memory.peak {
                next.memory
            } else {
                self.memory
            },
        }
    }
}

/// One workload of concurrent clients. Every client has the same resource observation window.
fn together(commands: &[Command], collect: bool) -> Result<Cost, String> {
    let specs: Vec<_> = commands
        .iter()
        .map(|command| ProcessSpec {
            deadline: Some(BUILD),
            ..spec(command)
        })
        .collect();
    let (cost, results) = measured(&specs, collect)?;
    for (spec, ran) in specs.iter().zip(results) {
        if ran.status != Status::Exited(0) {
            let mut errors = Vec::new();
            ran.stderr
                .reader()
                .and_then(|mut reader| reader.read_to_end(&mut errors))
                .map_err(named(&spec.program))?;
            return Err(command_error(spec, ran.status, &String::from_utf8_lossy(&errors)));
        }
    }
    Ok(cost)
}

/// Runs `commands` at once as one workload ([`measured`]). Gives the cost, and the exit status and both streams of each
/// client.
fn clients(commands: &[Command]) -> Result<(Cost, Vec<(Status, String)>), String> {
    let specs: Vec<_> = (commands.iter())
        .map(|command| ProcessSpec {
            stdout: true,
            deadline: Some(BUILD),
            ..spec(command)
        })
        .collect();
    let (cost, results) = measured(&specs, true)?;
    let mut outputs = Vec::new();
    for (spec, ran) in specs.iter().zip(results) {
        let (mut text, mut errors) = (String::new(), Vec::new());
        (ran.stdout.reader())
            .and_then(|mut reader| reader.read_to_string(&mut text))
            .map_err(named(&spec.program))?;
        (ran.stderr.reader())
            .and_then(|mut reader| reader.read_to_end(&mut errors))
            .map_err(named(&spec.program))?;
        text.push_str(&String::from_utf8_lossy(&errors));
        outputs.push((ran.status, text));
    }
    Ok((cost, outputs))
}

/// Alternates the release binary with and without collection. Both arms use the same workspace and private outputs.
fn observer(name: &str, sr: &Path, summary: &mut Summary) -> Result<(), String> {
    let project = bench::checkout(name)?;
    let channel = bench::project_toolchain(&project)?;
    let cargo = cargo_binary(&channel)?;
    summary.version("cargo", &cargo)?;
    let compiler = sr_toolchain(&cargo, &channel);
    bench::trial_worktrees(&project, 1, false, |trees| {
        let tree = &trees[0];
        let mut work = scratch("observer")?;
        let build = |store: &Path| {
            sr_command(
                sr,
                tree,
                (store, &compiler),
                &["build", "--locked", "--offline", "--workspace"],
            )
        };
        let shared = work.join("warm");
        step(
            "import the observer workspace",
            &mut sr_command(sr, tree, (&shared, &compiler), &["import"]),
        )?;
        step(
            "prepare the observer sources",
            &mut sr_command(sr, tree, (&shared, &compiler), &["fetch", "--locked"]),
        )?;
        let mut warm = Turns::of("collector off");
        let mut single = Turns::of("collector off");
        let mut cold = Turns::of("collector off");
        {
            step("prepare the warm no-op", &mut build(&shared))?;
            let noop = |collect| together(&[build(&shared)], collect);
            warm.turn(0, || noop(false), || noop(true))?;
            let clients = |count, collect| {
                remove_tree(&tree.join("target"))?;
                let mut private = scratch("observer-cold")?;
                let store = private.join("store");
                step(
                    "prepare the cold source cache",
                    &mut sr_command(sr, tree, (&store, &compiler), &["fetch", "--locked"]),
                )?;
                let commands: Vec<_> = (0..count).map(|_| build(&store)).collect();
                let cost = together(&commands, collect)?;
                private.keep = false;
                Ok(cost)
            };
            single.turn(0, || clients(1, false), || clients(1, true))?;
            cold.turn(0, || clients(5, false), || clients(5, true))?;
        }
        let mut scaling = Turns::of("sr (one client)");
        for (&one, &five) in single.sr.iter().zip(&cold.sr) {
            scaling.push(one, five);
        }
        summary.publish(&scaling, format!("{name} cold, one / five clients in one worktree"));
        summary.publish(&warm, format!("{name} warm no-op, collector off / on"));
        summary.publish(&single, format!("{name} cold, one client, collector off / on"));
        summary.publish(&cold, format!("{name} cold, five clients, collector off / on"));
        work.keep = false;
        Ok(())
    })
}

/// Removes the tree at `path`, which a view of subrosa can hold. A path with no entry is no error.
pub(crate) fn remove_tree(path: &Path) -> Result<(), String> {
    match subrosa::sys::fs::remove_protected(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {error}", path.display())),
        _ => Ok(()),
    }
}
/// Compare names, contents and link targets with a reference tree outside the timer.
fn check_tree(expected: &Path, actual: &Path) -> std::io::Result<()> {
    let names = |dir| -> std::io::Result<BTreeSet<OsString>> {
        fs::read_dir(dir)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect()
    };
    let expected_names = names(expected)?;
    if expected_names != names(actual)? {
        return Err(std::io::Error::other("the entry names differ from the reference"));
    }
    for name in expected_names {
        let (expected, actual) = (expected.join(&name), actual.join(name));
        let kind = fs::symlink_metadata(&expected)?.file_type();
        if kind != fs::symlink_metadata(&actual)?.file_type() {
            return Err(std::io::Error::other("the entry kind differs from the reference"));
        }
        if kind.is_dir() {
            check_tree(&expected, &actual)?;
        } else if kind.is_symlink() {
            if fs::read_link(&expected)? != fs::read_link(&actual)? {
                return Err(std::io::Error::other("the link target differs from the reference"));
            }
        } else if fs::read(&expected)? != fs::read(&actual)? {
            return Err(std::io::Error::other("the file contents differ from the reference"));
        }
    }
    Ok(())
}
