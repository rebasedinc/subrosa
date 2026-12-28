//! Running child processes in a deliberate, reported environment, and the file I/O of each task, whose errors name
//! their file.

use std::{
    ffi::OsString,
    fmt::Display,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

use crate::manifest;

/// The workspace root: the parent of this package's manifest directory.
pub(crate) fn root() -> &'static Path {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest.parent().unwrap_or(manifest)
}

/// The error of an operation on the file or directory `path`, which names it.
pub(crate) fn named<E: Display>(path: impl AsRef<Path>) -> impl FnOnce(E) -> String {
    move |error| format!("{}: {error}", path.as_ref().display())
}

/// The text of the file `path`.
pub(crate) fn read(path: impl AsRef<Path>) -> Result<String, String> {
    fs::read_to_string(&path).map_err(named(&path))
}

/// Writes `bytes` to the file `path`. It creates the directory of the file first.
pub(crate) fn write(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> Result<(), String> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(named(parent))?;
    }
    fs::write(path, bytes).map_err(named(path))
}

/// Removes the directory `path` and all that it holds, if it exists.
pub(crate) fn clear(path: impl AsRef<Path>) -> Result<(), String> {
    match fs::remove_dir_all(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(named(&path)(error)),
        _ => Ok(()),
    }
}

/// The workspace manifests that each routine gate builds. The root manifest comes first.
/// Each workspace commits its lockfile. Only `cargo xtask update` changes them.
pub(crate) const WORKSPACES: &[&str] = &["Cargo.toml", "fuzz/Cargo.toml"];

/// Every Cargo workspace with a committed lockfile, including the standalone comparison tool.
pub(crate) fn manifests() -> impl Iterator<Item = &'static str> {
    WORKSPACES.iter().copied().chain(["tools/resolve-compare/Cargo.toml"])
}

/// Variables that would change compilation or bless test results without
/// notice. Qualification removes them. `xtask` sets the ones it needs
/// explicitly (the `RUSTFLAGS` of the fuzzer, `-D warnings` for rustdoc).
pub(crate) const SCRUBBED: &[&str] = &[
    "SUBROSA_BLESS",
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "RUSTDOCFLAGS",
    "CARGO_ENCODED_RUSTDOCFLAGS",
    "RUSTC",
    "RUSTDOC",
    "CARGO_TARGET_DIR",
    "CARGO_BUILD_TARGET",
    "CARGO_BUILD_TARGET_DIR",
    "CARGO_BUILD_BUILD_DIR",
    "CARGO_BUILD_PROFILE",
    "CARGO_INSTALL_PROFILE",
    "CARGO_INCREMENTAL",
    "RUSTC_BOOTSTRAP",
    "CI",
];

/// Names of ambient compiler overrides that qualification removes.
pub(crate) fn overrides() -> impl Iterator<Item = OsString> {
    SCRUBBED
        .iter()
        .map(OsString::from)
        .chain(std::env::vars_os().filter_map(|(name, _)| {
            let text = name.to_string_lossy();
            #[cfg(windows)]
            let text = text.to_ascii_uppercase();
            (text.starts_with("CARGO_PROFILE_")
                || (text.starts_with("CARGO_TARGET_")
                    && (text.ends_with("_RUSTFLAGS") || text.ends_with("_RUSTDOCFLAGS"))))
            .then_some(name)
        }))
}

/// Applies the qualification environment: exactly the toolchain pinned in
/// `rust-toolchain.toml`, with no ambient compiler flags or profile variables.
///
/// `RUSTUP_TOOLCHAIN` is set, not removed: Cargo runs `rustc` from each
/// registry crate's own directory, where rustup would otherwise fall back to
/// the user's default toolchain. A missing toolchain fails instead of being
/// installed, and no `rustc` wrapper runs, including one configured in
/// `~/.cargo/config.toml` (an empty variable overrides it).
pub(crate) fn qualified(command: &mut Command) -> &mut Command {
    for name in overrides() {
        command.env_remove(name);
    }
    match pinned() {
        Ok(channel) => command.env("RUSTUP_TOOLCHAIN", channel),
        // `tools-check` reports the unreadable pin. Nothing may run on a guess.
        Err(_) => command.env("RUSTUP_TOOLCHAIN", "unreadable-rust-toolchain-toml"),
    };
    // Cargo builds with no incremental state when `CI` is set, so it built this program that way. The same choice for the
    // child lets it take those units again.
    if std::env::var_os("CI").is_some() {
        command.env("CARGO_INCREMENTAL", "0");
    }
    command
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("RUSTC_WRAPPER", "")
        .env("RUSTC_WORKSPACE_WRAPPER", "")
        // Empty ordinary flags override Cargo configuration. Callers can still set their required flags.
        .env("RUSTFLAGS", "")
        .env("RUSTDOCFLAGS", "")
}

/// What `git` gives in this checkout, with the configuration of the user.
pub(crate) fn user_git(args: &[&str]) -> Result<String, String> {
    output(Command::new("git").args(args).current_dir(root()))
}

/// The commit of this checkout, or `None` when a file differs from it.
pub(crate) fn commit() -> Result<Option<String>, String> {
    let clean = user_git(&["status", "--porcelain", "--untracked-files=normal"])?.is_empty();
    let id = user_git(&["rev-parse", "HEAD"])?;
    Ok(clean.then_some(id))
}

/// The pinned channel, read once.
fn pinned() -> Result<&'static str, &'static str> {
    static PINNED: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
    PINNED
        .get_or_init(|| pinned_toolchain().map(|toolchain| toolchain.channel))
        .as_deref()
        .map_err(String::as_str)
}

/// A Cargo command run from the workspace root in the qualification
/// environment.
pub(crate) fn cargo(args: &[&str]) -> Command {
    cargo_in(root(), args)
}

/// A Cargo command from the pinned toolchain, run from `dir` in the qualification environment.
/// Its flags are those of the alias in `.cargo/config.toml`. Four threads read and check each crate, and rustc takes two
/// by default. With eight, the compile of the library needs more memory than a host with 8 GB has.
/// A benchmark that selects another toolchain uses `bench::plain_cargo`.
pub(crate) fn cargo_in(dir: &Path, args: &[&str]) -> Command {
    let mut command = pinned_command("cargo");
    command.args(args).current_dir(dir);
    qualified(&mut command).env("RUSTFLAGS", "-Zthreads=4");
    command
}

/// The standard output of `program` run from the root in the qualification
/// environment.
pub(crate) fn probe(program: &str, args: &[&str]) -> Result<String, String> {
    let mut command = if program == "rustup" {
        Command::new(program)
    } else {
        pinned_command(program)
    };
    command.args(args).current_dir(root());
    output(qualified(&mut command))
}

/// Finds Cargo in an installed toolchain. A missing channel stops the caller.
pub(crate) fn installed_cargo(channel: &str) -> Result<PathBuf, String> {
    probe("rustup", &["which", "--toolchain", channel, "cargo"]).map(|path| PathBuf::from(path.trim()))
}

/// Uses the pinned toolchain for execution and version probes, independent of `$CARGO` and PATH tool proxies.
fn pinned_command(program: &str) -> Command {
    let mut command = Command::new("rustup");
    command.args(["run", pinned().unwrap_or("unreadable-rust-toolchain-toml"), program]);
    command
}

/// What the pinned `rustc -vV` reports.
pub(crate) struct RustcVersion(String);

impl RustcVersion {
    pub(crate) fn query() -> Result<Self, String> {
        probe("rustc", &["-vV"]).map(Self)
    }

    /// The host triple of the pinned rustc.
    pub(crate) fn host() -> Result<String, String> {
        Ok(Self::query()?
            .field("host")
            .ok_or("rustc -vV names no host")?
            .to_owned())
    }

    /// The value of the `name: value` line, such as `host`.
    pub(crate) fn field(&self, name: &str) -> Option<&str> {
        self.0
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
    }
}

/// Runs `command` as the step named `name`, failing with its exit status. Its last line names the step, because another
/// step can run at the same time.
pub(crate) fn step(name: &str, command: &mut Command) -> Result<(), String> {
    eprintln!("── {name}");
    let started = Instant::now();
    child(name, command)?;
    eprintln!("   {name}: ok in {:.2}s", started.elapsed().as_secs_f64());
    Ok(())
}

/// Starts a gate step whose command reports its own completion and time.
pub(crate) fn reported_step(name: &str, command: &mut Command) -> Result<(), String> {
    eprintln!("{name} running");
    child(name, command)
}

/// Runs a child with the terminal of the parent. Gives its name when it fails.
fn child(name: &str, command: &mut Command) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|error| format!("{name}: could not start {:?}: {error}", command.get_program()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{name} failed ({status})"))
    }
}

/// A `git` command that does not depend on the configuration of the developer.
/// It uses no global or system config, no hooks, no line-ending conversion, a
/// fixed identity and commit date, and the C locale. Fixtures built with it are
/// identical on each machine.
pub(crate) fn git(dir: &Path) -> Command {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.eol=lf",
            "-c",
            "core.longpaths=true",
            "-c",
            "commit.gpgsign=false",
        ])
        .env("GIT_CONFIG_GLOBAL", null)
        // git before 2.32 reads no `GIT_CONFIG_GLOBAL`, so a home with no configuration hides that of the developer.
        .env("HOME", dir.join(".no-home"))
        .env("XDG_CONFIG_HOME", dir.join(".no-home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "subrosa fixtures")
        .env("GIT_AUTHOR_EMAIL", "fixtures@subrosa.invalid")
        .env("GIT_COMMITTER_NAME", "subrosa fixtures")
        .env("GIT_COMMITTER_EMAIL", "fixtures@subrosa.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .env("LC_ALL", "C");
    command
}

/// The standard output of a command, or an error naming it.
pub(crate) fn output(command: &mut Command) -> Result<String, String> {
    let output = command
        .output()
        .map_err(|error| format!("could not run {:?}: {error}", command.get_program()))?;
    if !output.status.success() {
        return Err(format!(
            "{:?} failed: {}",
            command.get_program(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// A toolchain pinned by a `rust-toolchain.toml`.
pub(crate) struct Toolchain {
    pub(crate) channel: String,
    /// The components it requires on every host.
    pub(crate) components: Vec<String>,
}

/// The toolchain `dir/rust-toolchain.toml` pins, or `None` when there is no
/// such file or it names no channel.
pub(crate) fn toolchain_in(dir: &Path) -> Result<Option<Toolchain>, String> {
    let path = dir.join("rust-toolchain.toml");
    if !path.exists() {
        return Ok(None);
    }
    manifest::read(&path, |document| {
        let table = manifest::keyed(document.table(document.root(), "toolchain"), "toolchain")?
            .ok_or("no [toolchain] table")?;
        let Some(channel) = manifest::keyed(document.string(table, "channel"), "channel")? else {
            return Ok(None);
        };
        let components = manifest::strings(document, table, "components")?.unwrap_or_default();
        Ok(Some(Toolchain {
            channel: channel.to_owned(),
            components,
        }))
    })
}

pub(crate) fn pinned_toolchain() -> Result<Toolchain, String> {
    toolchain_in(root())?.ok_or_else(|| "rust-toolchain.toml pins no channel".to_owned())
}

/// The `sr` of this checkout. Each command of it takes a store and the pinned toolchain of rustup as a local toolchain,
/// as the Cargo lane takes it.
pub(crate) struct Sr {
    program: PathBuf,
    keys: [String; 2],
}

/// Puts a copy of `from` at `to` as a new file. A process of the old copy can still run, as the admission service of
/// an earlier gate does for ten minutes. A write in place would change its mapped program, and macOS then kills the next
/// start of that file for its invalid code signature (SIGKILL). The rename leaves the old file to that process.
pub(crate) fn replace(from: &Path, to: &Path) -> Result<(), String> {
    let next = to.with_added_extension("next");
    fs::copy(from, &next).map_err(named(&next))?;
    fs::rename(&next, to).map_err(named(to))
}

/// Builds the workspace binary once for a qualification run.
pub(crate) fn build_sr(name: &str) -> Result<PathBuf, String> {
    step(name, &mut cargo(&["build", "--locked", "--quiet", "--bin", "sr"]))?;
    Ok(root()
        .join("target/debug/sr")
        .with_extension(std::env::consts::EXE_EXTENSION))
}

impl Sr {
    /// Cargo builds `sr` in the step `name`. A copy in `dir` runs, because `sr build` writes `target/debug/sr` again.
    /// Each command takes the store `store`.
    pub(crate) fn build(name: &str, dir: &Path, store: &Path) -> Result<Self, String> {
        let binary = build_sr(name)?;
        for dir in [dir, store] {
            fs::create_dir_all(dir).map_err(named(dir))?;
        }
        let program = dir.join("sr").with_extension(std::env::consts::EXE_EXTENSION);
        replace(&binary, &program)?;
        let sysroot = probe("rustc", &["--print", "sysroot"])?;
        let keys = [
            format!("store={}", store.display()),
            format!("toolchains.{}={sysroot}", pinned_toolchain()?.channel),
        ];
        Ok(Self { program, keys })
    }

    /// The command `sr <words>` at the root of the checkout.
    pub(crate) fn command(&self, words: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        for key in &self.keys {
            command.args(["--set", key]);
        }
        command.args(words).current_dir(root());
        command
    }
}

/// The first Cargo or rustc error and the last 15 lines of a failed command.
pub(crate) fn tail(stderr: &str) -> String {
    let mut lines: Vec<_> = stderr.lines().rev().take(15).collect();
    lines.reverse();
    if let Some(cause) = stderr
        .lines()
        .find(|line| line.starts_with("error:") || line.starts_with("error["))
        && !lines.contains(&cause)
    {
        lines.insert(0, cause);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::cargo_in;
    use crate::scratch::Scratch;

    /// Cargo can print warnings after a failure. The benchmark must still show the compiler error.
    #[test]
    fn warnings_after_a_failed_build_keep_its_error() {
        let warnings = "warning: unused dependency\n".repeat(16);
        let error = "error[E0308]: mismatched types";
        assert_eq!(
            super::tail(&format!("{error}\n{warnings}")),
            format!("{error}{}", "\nwarning: unused dependency".repeat(15))
        );
    }

    /// Replacing `sr` must preserve the executable of a running admission service.
    /// An in-place copy caused macOS to kill the next `sr export` with SIGKILL. A hard link checks the original bytes.
    #[test]
    fn a_new_copy_of_sr_leaves_the_running_one_whole() {
        let scratch = Scratch::new("replace-sr").unwrap();
        let (from, to, held) = (scratch.join("built"), scratch.join("sr"), scratch.join("running"));
        fs::write(&to, b"old").unwrap();
        fs::hard_link(&to, &held).unwrap();
        fs::write(&from, b"new").unwrap();
        super::replace(&from, &to).unwrap();
        assert_eq!(
            (fs::read(&to).unwrap(), fs::read(&held).unwrap()),
            (b"new".to_vec(), b"old".to_vec())
        );
    }
    /// Qualified builds and documentation must ignore ambient compiler flags.
    /// The fixture sets invalid flags for both rustc and rustdoc, so either command fails if it inherits them.
    #[test]
    fn cargo_config_cannot_inject_compiler_flags() {
        let dir = Scratch::new("cargo-flags").unwrap();
        fs::create_dir_all(dir.join(".cargo")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"flag-fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[lib]\npath = \"lib.rs\"\n[workspace]\n",
        )
        .unwrap();
        fs::write(
            dir.join("Cargo.lock"),
            "version = 4\n[[package]]\nname = \"flag-fixture\"\nversion = \"0.0.0\"\n",
        )
        .unwrap();
        fs::write(dir.join("lib.rs"), "pub const VALUE: u8 = 7;\n").unwrap();
        fs::write(
            dir.join(".cargo/config.toml"),
            "[build]\nrustflags = [\"--invalid-ambient-rust-flag\"]\nrustdocflags = [\"--invalid-ambient-doc-flag\"]\n",
        )
        .unwrap();
        for verb in ["check", "doc"] {
            let output = cargo_in(&dir, &[verb, "--locked", "--offline"]).output().unwrap();
            assert_eq!(
                output.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
