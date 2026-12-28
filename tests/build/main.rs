//! End-to-end `sr build` tests. Uses the real binary, small workspaces, pinned toolchain,
//! clean environment, and scratch stores. Expected output is written by hand from the fixture and the designs.

mod admission;
mod basics;
mod checks;
mod ci;
mod compat;
mod doc;
mod edit;
mod fmt;
mod fuzz;
mod host;
mod imported;
mod jobs;
#[cfg(feature = "toolchain")]
mod lint;
#[cfg(feature = "toolchain")]
mod lsp;
mod output;
mod place;
#[cfg(target_os = "linux")]
mod programs;
mod publish;
mod reuse;
mod run;
mod shell;
mod since;
mod sources;
mod store;
#[cfg(feature = "toolchain")]
mod syntax;
mod team;
mod test;
mod toolchain;
mod utf8;
use admission::pending_handoffs;
use basics::entries;
use ci::{coded, ends, imported, obligations, required};
use doc::{doc_events, doc_step};
use edit::{assert_doc_crates, doc_edit, doc_fixture, doc_run, doc_started, doc_tree};
use fuzz::{bounded, exit_of, grouped_cases, grouped_root, owned};
use host::UNTRACKED;
use jobs::Gate;
use output::editor_scratch;
use publish::listing_of_cargo;
use since::{compiled, invariants, old_rustc, records, selections, unused, unused_externs, unused_findings};
use sources::{CFG_IF, CFG_IF_ARCHIVE, TABLE, archived, packaged, publishable};
use store::live;
use test::{await_file, await_until, diagnostics_of, edit_line, keys, settled};
use utf8::{assignments, ci_fixture, item_ends, partitioned};

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

#[path = "../support/flushed.rs"]
mod flushed;
#[cfg(not(windows))]
#[path = "../support/macho.rs"]
mod macho;
#[path = "../support/registry.rs"]
mod registry;
#[path = "../support/mod.rs"]
mod support;
#[cfg(unix)]
use support::terminal;
use support::{cargo, git, json, origin, pinned, reaped, scratch};

/// The selected fields of each test case in lexical order.
fn case_fields<const N: usize>(stdout: &str, fields: [&str; N]) -> Vec<String> {
    let mut cases: Vec<_> = records(stdout, "case")
        .into_iter()
        .map(|line| {
            let case = json::Json::parse(line);
            fields.map(|key| case.get(key).text()).join(" ")
        })
        .collect();
    cases.sort_unstable();
    cases
}

fn case_outcomes(stdout: &str) -> Vec<String> {
    case_fields(stdout, ["crate", "name", "outcome"])
}

/// The root manifest of a workspace of `members` on the pinned toolchain, then `more`.
fn manifest(members: &[&str], more: &str) -> String {
    let members: Vec<String> = members.iter().map(|member| format!("\"{member}\"")).collect();
    let pin = pinned::channel();
    format!(
        "[workspace]\nmembers = [{}]\n\n[toolchain]\nchannel = \"{pin}\"\n{more}",
        members.join(", ")
    )
}

/// The table of a root manifest that selects rustfmt for `sr fmt`.
const RUSTFMT: &str = "\n[format]\nengine = \"rustfmt\"\n";

/// A fresh workspace with two crates and a store. A failed test keeps its files and process traces.
struct Scratch(scratch::Scratch);

impl Scratch {
    fn new(name: &str) -> Self {
        let scratch = Self(scratch::Scratch::new(name).unwrap());
        scratch.root(&["util", "app"], "");
        scratch.write("util/subrosa.toml", "[package]\nname = \"util\"\n");
        scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hi\"\n}\n");
        scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nutil = true\n");
        scratch.write(
            "app/src/main.rs",
            "fn main() {\n    println!(\"{}\", util::greet());\n}\n",
        );
        scratch
    }

    /// Writes the root manifest of a workspace of `members` on the pinned toolchain, then `more` ([`manifest`]).
    fn root(&self, members: &[&str], more: &str) {
        self.write("subrosa.toml", &manifest(members, more));
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Makes each incremental compile of the workspace give the same bytes in each store. On Linux, an incremental
    /// object with debug information names its `.dwo` file by a random string of its session.
    fn repeatable(&self) {
        if cfg!(target_os = "linux") {
            let root = fs::read_to_string(self.0.join("subrosa.toml")).unwrap();
            let profiles = "[profile.dev]\ndebug = \"none\"\n\n[profile.test]\ndebug = \"none\"\n";
            self.write("subrosa.toml", &format!("{root}\n{profiles}"));
        }
    }

    /// Runs `sr --set store=<scratch> <args>` with the pinned toolchain and the variables of the host that its linker
    /// reads.
    fn sr(&self, args: &[&str]) -> Output {
        let output = self.command(args).output().unwrap();
        eprintln!(
            "subrosa {}: {}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    /// Writes the lock that the manifests need.
    fn lock(&self) {
        assert_eq!(self.sr(&["lock", "--offline"]).status.code(), Some(0));
    }

    /// The exit code and the stdout of `sr <args>` in the store `store` beside the workspace, as [`Scratch::command`]
    /// runs it.
    fn sr_in(&self, store: &str, args: &[&str]) -> (Option<i32>, String) {
        let store = format!("store={}", self.0.parent().unwrap().join(store).display());
        let output = self.command(&[&["--set", &store][..], args].concat()).output().unwrap();
        (output.status.code(), String::from_utf8(output.stdout).unwrap())
    }

    fn command(&self, args: &[&str]) -> Command {
        #[cfg(windows)]
        if !args.contains(&"--trace") {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let traces = self.traces();
            fs::create_dir_all(&traces).unwrap();
            let turn = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let trace = traces.join(format!("{turn}.json"));
            return self.untraced(&[&["--trace", trace.to_str().unwrap()], args].concat());
        }
        self.untraced(args)
    }

    /// [`Scratch::command`] with no trace of its own on Windows. A trace gives each build a worker process.
    fn untraced(&self, args: &[&str]) -> Command {
        let store = format!("store={}", self.0.join("store").display());
        let mut command = support::sr(&self.0);
        command.args(["--set", &store]);
        for (key, value) in pinned::keys(pinned::channel(), pinned::sysroot()) {
            command.args(["--set", &format!("{key}={value}")]);
        }
        command.args(args);
        cargo::host(&mut command);
        command
    }

    /// Why each action of each build script ran in the last build that ran an action. The lines keep the order of
    /// `sr why rebuild build-script-build`, with none of an action that took its earlier result.
    fn why_scripts_ran(&self) -> Vec<String> {
        let why = self.sr(&["why", "rebuild", "build-script-build"]).stdout;
        (String::from_utf8(why).unwrap().lines())
            .filter_map(|line| Some(line.split_once(": ")?.1.to_owned()))
            .filter(|why| why != "took its earlier result")
            .collect()
    }

    /// Runs a command with at most `files` open descriptors in its child.
    #[cfg(unix)]
    fn limited(&self, args: &[&str], files: u32) -> Output {
        self.under_limit(&self.command(args), &format!("ulimit -n {files}"))
            .output()
            .unwrap()
    }

    /// Runs the same command after the shell sets a resource limit for its process.
    #[cfg(unix)]
    fn under_limit(&self, command: &Command, limit: &str) -> Command {
        let mut shell = Command::new("sh");
        shell
            .args(["-c", &format!("{limit} && exec \"$0\" \"$@\"")])
            .arg(command.get_program())
            .args(command.get_args())
            .current_dir(&self.0)
            .env_clear()
            .envs(command.get_envs().filter_map(|(name, value)| Some((name, value?))));
        shell
    }

    /// Traces stay outside the workspace, so a trace cannot change an input listing.
    #[cfg(windows)]
    fn traces(&self) -> PathBuf {
        self.0.parent().unwrap().join("traces")
    }

    /// The output directory of each action in the store: not that of the tracer, which the first traced build writes.
    fn outputs(&self) -> Vec<PathBuf> {
        let out = self.0.join("store/out");
        let tracer = |dir: &PathBuf| {
            (fs::read_dir(dir).unwrap().flatten()).any(|file| file.file_name().to_string_lossy().contains("sr_tracer"))
        };
        let mut dirs: Vec<PathBuf> = (fs::read_dir(&out).into_iter().flatten().flatten())
            .map(|dir| dir.path())
            .filter(|dir| !tracer(dir))
            .collect();
        dirs.sort();
        dirs
    }

    /// Gives the store the fact collector of the pinned toolchain, so each check collects facts. Its build takes seconds,
    /// so the first query of one shared project builds it for each test.
    #[cfg(feature = "toolchain")]
    fn collects(&self) {
        let shared = Path::new(env!("CARGO_TARGET_TMPDIR")).join("collector");
        fs::create_dir_all(shared.join("one/src")).unwrap();
        let lock = fs::File::create(shared.join("tests.lock")).unwrap();
        lock.lock().unwrap();
        fs::write(shared.join("subrosa.toml"), manifest(&["one"], "")).unwrap();
        fs::write(shared.join("one/subrosa.toml"), "[package]\nname = \"one\"\n").unwrap();
        fs::write(shared.join("one/src/lib.rs"), "pub fn one() {}\n").unwrap();
        let store = format!("store={}", shared.join("store").display());
        for args in [
            &["check"][..],
            &["query", "code", "--operation", "symbols", "one/src/lib.rs"],
        ] {
            let mut command = self.untraced(&[&["--set", &store], args].concat());
            let output = command.current_dir(&shared).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
        let drivers = "store/toolchains-v1/drivers";
        for driver in fs::read_dir(shared.join(drivers)).unwrap().flatten() {
            let to = self.0.join(drivers).join(driver.file_name());
            fs::create_dir_all(&to).unwrap();
            for file in fs::read_dir(driver.path()).unwrap().flatten() {
                let to = to.join(file.file_name());
                if !to.exists() {
                    fs::copy(file.path(), to).unwrap();
                }
            }
        }
    }

    /// Changes one byte of the last `text` in the facts file of the store that holds it. Each row of the file stays valid.
    #[cfg(feature = "toolchain")]
    fn damage_facts(&self, text: &str) {
        let dirs = self.outputs().into_iter().chain([self.0.join("store/blobs-v1")]);
        let (file, mut bytes, at) = dirs
            .filter_map(|dir| fs::read_dir(dir).ok())
            .flat_map(|files| files.map(|file| file.unwrap().path()).filter(|path| path.is_file()))
            .find_map(|path| {
                let bytes = fs::read(&path).unwrap();
                let at = bytes.windows(text.len()).rposition(|held| held == text.as_bytes())?;
                bytes.starts_with(b"sr-facts").then_some((path, bytes, at))
            })
            .unwrap();
        bytes[at] ^= 1;
        fs::remove_file(&file).unwrap();
        fs::write(file, bytes).unwrap();
    }
}

/// The inode on Unix or the creation time on Windows. A replacement gets a new value.
fn file_identity(metadata: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    return std::os::unix::fs::MetadataExt::ino(metadata);
    #[cfg(windows)]
    return std::os::windows::fs::MetadataExt::creation_time(metadata);
}

/// Whether the volume of `dir` clones a file, by a probe that is not subrosa. Windows has no call that only clones, so
/// subrosa takes a hard link there.
fn clones(dir: &Path) -> bool {
    if cfg!(target_os = "macos") {
        let text = |command: &mut Command| String::from_utf8(command.output().unwrap().stdout).unwrap();
        let listed = text(Command::new("df").arg(dir));
        let device = listed.lines().last().unwrap().split_whitespace().next().unwrap();
        let mounts = text(&mut Command::new("mount"));
        let mount = mounts.lines().find(|line| line.starts_with(&format!("{device} on ")));
        return mount.unwrap().contains("(apfs");
    }
    if cfg!(windows) {
        return false;
    }
    let (from, to) = (dir.join("clone-probe"), dir.join("clone-probe-copy"));
    fs::write(&from, b"probe").unwrap();
    let cloned = Command::new("cp")
        .arg("--reflink=always")
        .args([&from, &to])
        .output()
        .unwrap();
    fs::remove_file(&from).unwrap();
    fs::remove_file(&to).unwrap_or_default();
    cloned.status.success()
}

/// Makes `link` lead to the directory `target`: a symbolic link on Unix, and on Windows a junction, which takes no
/// privilege.
fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let made = (Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target))
            .output()
            .unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    }
}

/// Gives the file `path` the extended attribute `name` with the value `value`.
#[cfg(unix)]
#[expect(unsafe_code, reason = "the standard library sets no extended attribute")]
fn tag(path: &Path, name: &std::ffi::CStr, value: &str) {
    let path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: both names end with a NUL byte, and the value holds its bytes.
    let set = unsafe {
        #[cfg(target_os = "macos")]
        let set = libc::setxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0);
        #[cfg(target_os = "linux")]
        let set = libc::setxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0);
        set
    };
    assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
}

/// Moves the time of the file `path`, or of each file and directory below the directory `path`, an hour back.
/// Stamps taken less than 2 s after file timestamps are racy (`engine::inputs`). The next run rereads the file and
/// saves state.
fn age(path: &Path) {
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    // The walk follows no link: a store links the binary of subrosa, and its time names the state of each test.
    let paths: Vec<PathBuf> = match path.is_dir() {
        true => (fs::read_dir(path).into_iter().flatten().flatten())
            .filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_symlink()))
            .map(|entry| entry.path())
            .collect(),
        false => vec![path.to_path_buf()],
    };
    for path in paths {
        if path.is_dir() {
            age(&path);
        }
        let mut options = fs::File::options();
        // Windows opens a directory with `FILE_FLAG_BACKUP_SEMANTICS`, and sets its time with `FILE_WRITE_ATTRIBUTES`.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x0200_0000).access_mode(0x100);
        }
        #[cfg(unix)]
        options.read(true);
        let times = fs::FileTimes::new().set_modified(old);
        match options.open(&path) {
            Ok(file) => file.set_times(times).unwrap(),
            // The flush process of an operation can remove its mark meanwhile.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("{}: {error}", path.display()),
        }
    }
}

/// Sends the signal `signal` to the process `process`.
#[cfg(unix)]
fn signal(process: u32, signal: &str) {
    let sent = Command::new("kill").args(["-s", signal, &process.to_string()]).status();
    assert!(sent.unwrap().success());
}

/// Stops `child`, a running `sr`, and waits for its end.
#[cfg(unix)]
fn stop(child: std::process::Child) {
    use std::os::unix::process::ExitStatusExt;
    signal(child.id(), "INT");
    assert_eq!(exit_of(child, "a stopped `sr`").signal(), Some(libc::SIGINT));
}

/// As on Unix. Windows sends no interrupt to another process, so a kill ends `child`.
#[cfg(windows)]
fn stop(mut child: std::process::Child) {
    child.kill().unwrap();
    assert_eq!(exit_of(child, "a stopped `sr`").code(), Some(1));
}

/// The report of `output`: each line of its lock and its summary line ([`summary_of`]).
fn summary(output: &Output) -> String {
    summary_of(&String::from_utf8_lossy(&output.stderr))
}

/// Each lock change and the work counts of each result row. Strips durations, which vary between runs.
fn summary_of(stderr: &str) -> String {
    let mut report = String::new();
    for line in stderr.lines() {
        if line.starts_with("Locked ") {
            writeln!(report, "{line}").unwrap();
        } else if let Some(result) = support::build_outcome(line) {
            writeln!(report, "{result}").unwrap();
        } else if line.starts_with("Finished ")
            && let Some((start, rest)) = line.split_once(" in ")
            && let Some((_, counts)) = rest.split_once(" · ")
        {
            writeln!(report, "{start} · {counts}").unwrap();
        }
    }
    report
}
