//! The Cargo table: what subrosa does with each item of the surface of the Cargo of the pinned toolchain. It
//! is the one owner of each disposition. The import takes the code and the note of each report line of an item from
//! the row of its key, and SR0002 takes the way of subrosa of a flag of Cargo from the row of the flag.
//! `tests/fixtures/cargo/table.txt` lists the same items, by hand from the sources of Cargo.

use Disposition::{Changed, Contract, Facility, Invocation, Later, Lowered, Machine, Unsupported};
use Item::{Command, Config, Flag, Manifest, Toolchain, Variable};

use crate::cli::surface::{self, SURFACE};

/// One item of Cargo, and what subrosa does with it.
#[derive(Debug)]
pub(crate) struct Row {
    pub(crate) item: Item,
    pub(crate) disposition: Disposition,
    /// The way of subrosa in one sentence: the note of the report line, or the help of SR0002 for a flag. An `Invocation`
    /// row of a flag gives the form of subrosa, and a `Lowered` or `Facility` row of a command gives the command of subrosa. A
    /// `Machine` row gives the step of the machine, and the row of `alias.<name>` the step of the team, with `<value>` for
    /// the value of the item. A `Lowered` row gives the note of a form of the item that subrosa does not take.
    pub(crate) sr: &'static str,
    /// Whether a variable of the shell that sets the item adds no check to a run of Cargo: it changes the speed or the
    /// output. A run names each such variable in one warning (SR4004). `plan::shell` reads the variables of a flag, a
    /// profile, and a target.
    pub(crate) speed: bool,
}

/// Cargo reads these variables from the shell in this order to select its output directory.
pub(in crate::project) const TARGET_DIR: [&str; 2] = ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"];

/// The keys of the Cargo configuration that a variable of another name sets, each with its variables from the highest
/// precedence. Each other key has one variable ([`setter`]).
pub(crate) const ALIASES: [(&str, &[&str]); 7] = [
    (
        "build.rustflags",
        &["CARGO_ENCODED_RUSTFLAGS", "RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS"],
    ),
    (
        "build.rustdocflags",
        &["CARGO_ENCODED_RUSTDOCFLAGS", "RUSTDOCFLAGS", "CARGO_BUILD_RUSTDOCFLAGS"],
    ),
    ("build.rustc", &["RUSTC", "CARGO_BUILD_RUSTC"]),
    ("build.rustdoc", &["RUSTDOC", "CARGO_BUILD_RUSTDOC"]),
    ("build.rustc-wrapper", &["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"]),
    (
        "build.rustc-workspace-wrapper",
        &["RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER"],
    ),
    ("build.target-dir", &TARGET_DIR),
];

/// An item of Cargo. A segment in angle brackets, such as `<name>`, is a placeholder: it matches one segment of a key.
/// A placeholder before the last segment of an item matches one or more segments, such as a URL with dots.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Item {
    /// A command of Cargo.
    Command(&'static str),
    /// A flag of a command of Cargo, or of each command (`*`).
    Flag(&'static str, &'static str),
    /// A key of the configuration of Cargo, with `.` between its segments.
    Config(&'static str),
    /// A variable that Cargo or rustup reads, with `_` between its segments.
    Variable(&'static str),
    /// A key of `Cargo.toml`, with `.` between its segments.
    Manifest(&'static str),
    /// A key of the toolchain file of rustup, with `.` between its segments.
    Toolchain(&'static str),
}

/// What subrosa does with an item.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Disposition {
    /// A native home: the import writes it, with no line. subrosa takes a flag with its spelling.
    Lowered,
    /// A native home with the meaning of subrosa: the import writes it, with a SR3004 line.
    Changed,
    /// A native facility does it, so the import writes nothing (SR3008).
    Facility,
    /// Machine policy, which no project sets (SR3006).
    Machine,
    /// A flag of each run takes the place of the item (SR3009). For a flag, SR0002 gives the form of subrosa.
    Invocation,
    /// No native home (SR3002). For a flag, SR0002 gives the way of subrosa.
    Unsupported,
    /// A native home that subrosa does not give yet (SR3003), with the step that the team does.
    Later(&'static str),
    /// subrosa reads or sets the variable as Cargo does, so it has no line.
    Contract,
}

impl Disposition {
    /// The code of the report line of an item of a file or of the environment. `None` for an item with no line.
    pub(crate) fn code(self) -> Option<&'static str> {
        match self {
            Lowered | Contract => None,
            Changed => Some("SR3004"),
            Facility => Some("SR3008"),
            Machine => Some("SR3006"),
            Invocation => Some("SR3009"),
            Unsupported => Some("SR3002"),
            Later(_) => Some("SR3003"),
        }
    }
}

impl Row {
    /// The step of a `Machine` row or of the row of `alias.<name>` for the key `key` with the value `value`. Each
    /// placeholder takes the segment of the key at its place in the item. A placeholder that the key does not give stays.
    pub(crate) fn line(&self, key: &[&str], value: &str) -> String {
        let item = match self.item {
            Config(item) | Manifest(item) | Toolchain(item) => item,
            Command(_) | Flag(..) | Variable(_) => "",
        };
        let mut line = self.sr.to_owned();
        for (part, segment) in item.split('.').zip(key) {
            if part.starts_with('<') {
                line = line.replace(part, segment);
            }
        }
        line.replace("<value>", value)
    }
}

/// The row of the key `key` of the configuration of Cargo.
pub(crate) fn config(key: &[&str]) -> Option<&'static Row> {
    find(key, |item| match item {
        Config(item) => Some((item, '.')),
        _ => None,
    })
}

/// Whether a row of the configuration of Cargo names a key below the table at `key`.
pub(crate) fn below(key: &[&str]) -> bool {
    (CARGO.iter()).any(|row| matches!(row.item, Config(item) if fits(item, '.', key, false)))
}

/// The row of the key `key` of `Cargo.toml`.
pub(crate) fn manifest(key: &[&str]) -> Option<&'static Row> {
    find(key, |item| match item {
        Manifest(item) => Some((item, '.')),
        _ => None,
    })
}

/// The row of the key `key` of the toolchain file of rustup.
pub(crate) fn toolchain(key: &[&str]) -> Option<&'static Row> {
    find(key, |item| match item {
        Toolchain(item) => Some((item, '.')),
        _ => None,
    })
}

/// The key of the configuration of Cargo that the variable `name` sets, when [`ALIASES`] names it.
pub(crate) fn alias(name: &str) -> Option<&'static str> {
    (ALIASES.iter()).find_map(|(key, names)| names.contains(&name).then_some(*key))
}

/// The row of the variable `name`: its own row, else the row of the key of the configuration of Cargo that it sets
/// ([`alias`], [`setter`]). Each variable that sets `build.rustflags` takes the row of `RUSTFLAGS`, because subrosa takes
/// that key only from a file.
pub(crate) fn variable(name: &str) -> Option<&'static Row> {
    let name = match alias(name) {
        Some("build.rustflags") => "RUSTFLAGS",
        Some(key) => return config(&key.split('.').collect::<Vec<_>>()),
        None => name,
    };
    let key: Vec<&str> = name.split('_').collect();
    let own = find(&key, |item| match item {
        Variable(item) => Some((item, '_')),
        _ => None,
    });
    let set = || {
        (CARGO.iter())
            .filter_map(|row| match row.item {
                Config(item) => Some((row, setter(item))),
                _ => None,
            })
            .filter(|(_, setter)| fits(setter, '_', &key, true))
            .min_by_key(|(_, setter)| setter.matches('<').count())
            .map(|(row, _)| row)
    };
    own.or_else(|| name.starts_with("CARGO_").then(set).flatten())
}

/// The variable that sets the key `key` of the configuration of Cargo: `CARGO_` and the key in capitals, with `_` for
/// each `.` and `-`.
pub(crate) fn setter(key: &str) -> String {
    format!("CARGO_{}", key.to_uppercase().replace(['.', '-'], "_"))
}

/// The row of the command `name` of Cargo.
pub(crate) fn command(name: &str) -> Option<&'static Row> {
    (CARGO.iter()).find(|row| matches!(row.item, Command(command) if command == name))
}

/// The aliases that Cargo gives each project, each with its command.
pub(crate) const SHORT: [(&str, &str); 6] = [
    ("b", "build"),
    ("c", "check"),
    ("d", "doc"),
    ("r", "run"),
    ("rm", "remove"),
    ("t", "test"),
];

/// The flags of Cargo that only set what Cargo prints. The translation of an alias leaves each one out, and the value of
/// `--color` with it: subrosa sets its output itself.
pub(crate) const OUTPUT: &[&str] = &["-q", "--quiet", "-v", "-vv", "--verbose", "--color"];

/// The row of the flag `flag` of the command `command` of Cargo. The row of the command goes over the row of each
/// command. A row that keeps the spelling of the flag, or that gives a form of subrosa, holds only where the command of subrosa
/// in the place of `command` takes each option of that spelling or form. Else the flag has no
/// row, because subrosa refuses it there (SR0002).
pub(crate) fn flag(command: &str, flag: &str) -> Option<&'static Row> {
    let of =
        |wanted: &str| (CARGO.iter()).find(|row| matches!(row.item, Flag(at, name) if at == wanted && name == flag));
    let row = of(command).or_else(|| of("*"))?;
    let spelling = match row.disposition {
        Lowered => flag,
        Invocation => row.sr,
        _ => return Some(row),
    };
    let sr = sr_command(command)?;
    let mut options = spelling.split(' ').filter(|word| word.starts_with('-'));
    options.all(|option| takes(sr, option)).then_some(row)
}

/// The command of subrosa in the place of the command `command` of Cargo: the command and each subcommand that the words of
/// its row name. A name that no command of Cargo has names the command of subrosa itself, as SR0002 names one (`sr lock`).
/// `None` when subrosa has no command in its place.
fn sr_command(command: &str) -> Option<&'static surface::Command> {
    let Some(row) = self::command(command) else {
        return SURFACE.commands.iter().find(|sr| sr.name == command);
    };
    let row = Some(row).filter(|row| matches!(row.disposition, Lowered | Facility))?;
    let mut words = row.sr.split(' ');
    let first = words.next()?;
    let mut sr = SURFACE.commands.iter().find(|sr| sr.name == first)?;
    for word in words {
        match sr.subcommands.iter().find(|subcommand| subcommand.name == word) {
            Some(subcommand) => sr = subcommand,
            None => break,
        }
    }
    Some(sr)
}

/// Whether the command `sr` takes the option `option`: `--` where it takes each word after it, else an option of the
/// command or of each command, by its long or its short name.
fn takes(sr: &surface::Command, option: &str) -> bool {
    if option == "--" {
        return sr.args.iter().any(|arg| arg.rest);
    }
    let named = |opt: &surface::Opt| match option.strip_prefix("--") {
        Some(long) => opt.long == long,
        None => opt.short.is_some_and(|short| option == format!("-{short}")),
    };
    (SURFACE.global_options.iter()).chain(sr.options).any(named)
}

/// The row whose item, which `of` takes from it with its separator, matches `key`. Of two rows that match, the row with
/// fewer placeholders wins.
fn find(key: &[&str], of: impl Fn(&Item) -> Option<(&'static str, char)>) -> Option<&'static Row> {
    (CARGO.iter())
        .filter_map(|row| Some((row, of(&row.item)?)))
        .filter(|(_, (item, separator))| fits(item, *separator, key, true))
        .min_by_key(|(_, (item, _))| item.matches('<').count())
        .map(|(row, _)| row)
}

/// Whether `key` matches `item`, whose segments `separator` splits: each segment of the item equals one segment of the
/// key, and each placeholder takes one segment, or one or more before the last segment of the item. With `whole`, the
/// key matches the whole item, else a start of the item with at least one segment after it.
fn fits(item: &str, separator: char, key: &[&str], whole: bool) -> bool {
    let (first, rest) = item
        .split_once(separator)
        .map_or((item, None), |(first, rest)| (first, Some(rest)));
    let taken = match key.first() {
        None => return false,
        Some(_) if first.starts_with('<') && rest.is_some() => 1..=key.len(),
        Some(_) if first.starts_with('<') => 1..=1,
        Some(segment) if first == *segment => 1..=1,
        Some(_) => return false,
    };
    taken.into_iter().any(|taken| match (rest, &key[taken..]) {
        (None, left) => whole && left.is_empty(),
        (Some(_), []) => !whole,
        (Some(rest), left) => fits(rest, separator, left, whole),
    })
}

const fn row(item: Item, disposition: Disposition, sr: &'static str) -> Row {
    Row {
        item,
        disposition,
        sr,
        speed: false,
    }
}

/// The row of an item whose variable adds no check to a run of Cargo.
const fn speed(item: Item, disposition: Disposition, sr: &'static str) -> Row {
    Row {
        item,
        disposition,
        sr,
        speed: true,
    }
}

const NO_VALUE: &str = "subrosa takes no such value";
const PROFILE: &str = "native profiles have no such value";
const IGNORED: &str = "Cargo ignores it, and so does subrosa";
const TOOLCHAIN: &str =
    "subrosa runs the toolchain that `subrosa.lock` records, or a local one of the machine key `toolchains.<name>`";
const WRAPPER: &str = "subrosa runs no wrapper of rustc: it keys and reuses each compile itself";
const TOKEN: &str = "subrosa reads a token only from a credential provider, never as plain text";
const STORE: &str = "subrosa keeps each output in its store, and copies each final file into `target/` of the root";
const TERMINAL: &str = "subrosa sets its output from the terminal";
const DOCS: &str = "`sr doc` passes no flag of a project to rustdoc";
const UNDOCUMENTED: &str = "`sr doc` documents only the library and the binaries of a package";
const FOR_DOCS: Disposition = Later("keep it for `cargo doc`");
const RELEASE: &str = "subrosa takes it as `--profile release`";
const JOBS: &str = "subrosa takes it as the machine key `jobs` for the run";
const SAME: &str = "subrosa takes it with the meaning of Cargo";
const PASSED: &str = "subrosa passes each word after it to the program";
const TOKEN_KEPT: &str = "subrosa keeps no token: it reads the token of the credential provider of each registry";
const WITH_CARGO: Disposition = Later("run it with Cargo");
const TESTS: &str = "`sr test` runs each test of the root packages";
const BENCHES: &str = "`sr bench` runs each bench of the root packages";
const AUTHORS: &str = "crates.io shows no authors (RFC 3052)";
const PROVIDERS: &str = "subrosa names one credential provider for each registry";
const ONE_PROVIDER: Disposition =
    Later("name the provider of each registry in the machine key `registries.<name>.credential-provider`");
const INSTALL: &str = "subrosa installs no binary";
const FOR_INSTALL: Disposition = Later("keep `cargo install` for each tool");
pub(crate) const GIT_SOURCE: &str = "subrosa reads a source in place of a registry only from a sparse index";
pub(crate) const SPARSE: &str = "subrosa reads an index only over the sparse protocol";
const FLAGS: &str = "subrosa takes the flags of rustc only from the root `subrosa.toml`";
pub(crate) const ROOT_PATCH: &str = "subrosa takes a `[patch]` only from the root `subrosa.toml`";
pub(crate) const PUBLISH_AGE: &str = "subrosa takes the publish age only from the root `[policy]`";
const DOCTESTED: &str = "subrosa runs the doctests of a library only";
const BENCHED: &str = "`sr bench` runs each bench crate";
const PLUGIN: &str = "rustc takes no plugin, and Cargo ignores the key";
const HARNESS: &str = "native `harness` applies to test and bench crates";

/// Each row: the flags, the keys of the configuration, the variables, the keys of `Cargo.toml`, and the keys of the
/// toolchain file, each by its item.
pub(crate) const CARGO: &[Row] = &[
    // The commands of Cargo. A native home or facility gives the command of subrosa.
    row(Command("add"), Lowered, "add"),
    row(Command("bench"), Lowered, "bench"),
    row(Command("build"), Lowered, "build"),
    row(Command("check"), Lowered, "check"),
    row(Command("clean"), Lowered, "clean"),
    row(Command("clippy"), Facility, "check"),
    row(Command("doc"), Lowered, "doc"),
    row(Command("fetch"), Lowered, "fetch"),
    row(Command("fix"), WITH_CARGO, "subrosa applies no fix of rustc"),
    row(Command("fmt"), Lowered, "fmt"),
    row(Command("generate-lockfile"), Lowered, "lock"),
    row(Command("info"), WITH_CARGO, "subrosa shows no package of a registry"),
    row(Command("install"), FOR_INSTALL, INSTALL),
    row(Command("login"), WITH_CARGO, TOKEN_KEPT),
    row(Command("logout"), WITH_CARGO, TOKEN_KEPT),
    row(Command("metadata"), Lowered, "query --view resolved"),
    row(Command("new"), Lowered, "new"),
    row(
        Command("owner"),
        WITH_CARGO,
        "subrosa changes no owner of a package on its registry",
    ),
    row(Command("package"), Lowered, "package"),
    row(Command("publish"), Lowered, "publish"),
    row(Command("remove"), Lowered, "remove"),
    row(Command("run"), Lowered, "run"),
    row(Command("rustdoc"), FOR_DOCS, DOCS),
    row(Command("search"), WITH_CARGO, "subrosa shows no package of a registry"),
    row(Command("test"), Lowered, "test"),
    row(Command("tree"), Lowered, "why package <name>"),
    row(Command("uninstall"), FOR_INSTALL, INSTALL),
    row(Command("update"), Lowered, "update"),
    row(Command("vendor"), Lowered, "vendor"),
    row(Command("yank"), Lowered, "yank"),
    // The flags of Cargo: a flag of each command (`*`), else a flag of one command.
    row(Flag("*", "--all"), Invocation, "--workspace"),
    row(
        Flag("*", "--all-targets"),
        Invocation,
        "--kind lib --kind bin --kind test --kind bench --kind example",
    ),
    row(Flag("*", "--all-features"), Lowered, SAME),
    row(Flag("*", "--benches"), Invocation, "--kind bench"),
    row(Flag("*", "--bins"), Invocation, "--kind bin"),
    row(Flag("*", "--color"), Lowered, SAME),
    row(
        Flag("*", "--config"),
        Unsupported,
        "`--set <key>=<value>` sets a machine key for the run",
    ),
    row(Flag("*", "--examples"), Invocation, "--kind example"),
    row(Flag("*", "--features"), Lowered, SAME),
    row(
        Flag("*", "--exclude"),
        Unsupported,
        "name each member to take with `--package`",
    ),
    row(Flag("*", "--frozen"), Invocation, "--locked --offline"),
    row(
        Flag("*", "--ignore-rust-version"),
        Unsupported,
        "the `msrv` solution of `subrosa.lock` proves each `rust-version`",
    ),
    row(Flag("*", "--jobs"), Lowered, JOBS),
    row(
        Flag("*", "--keep-going"),
        Unsupported,
        "a failure stops only the actions that need its output, and `--fail-fast` stops each action",
    ),
    row(Flag("*", "--lib"), Invocation, "--kind lib"),
    row(Flag("*", "--locked"), Lowered, SAME),
    row(
        Flag("*", "--manifest-path"),
        Unsupported,
        "run subrosa in the directory of the manifest",
    ),
    row(
        Flag("*", "--message-format"),
        Unsupported,
        "`build --message-format=json` writes Cargo messages. `--format json` writes native records",
    ),
    row(Flag("build", "--message-format"), Lowered, SAME),
    row(Flag("*", "--no-default-features"), Lowered, SAME),
    row(Flag("*", "--offline"), Lowered, SAME),
    row(Flag("*", "--package"), Lowered, SAME),
    row(Flag("*", "--profile"), Lowered, SAME),
    row(Flag("*", "--quiet"), Unsupported, TERMINAL),
    row(Flag("*", "--release"), Lowered, RELEASE),
    row(Flag("*", "--target"), Lowered, SAME),
    row(Flag("*", "--target-dir"), Unsupported, STORE),
    row(Flag("*", "--tests"), Invocation, "--kind test"),
    row(
        Flag("*", "--timings"),
        Unsupported,
        "`sr query timings` shows where the time of the last build went, and `--trace <file>` writes a trace",
    ),
    row(Flag("*", "--unit-graph"), Invocation, "--plan"),
    row(Flag("*", "--verbose"), Unsupported, TERMINAL),
    row(
        Flag("*", "--workspace"),
        Lowered,
        "subrosa takes each member as a root package",
    ),
    row(Flag("*", "-F"), Lowered, "subrosa takes it as `--features`"),
    row(Flag("*", "-j"), Lowered, JOBS),
    row(Flag("*", "-p"), Lowered, SAME),
    row(Flag("*", "-q"), Unsupported, TERMINAL),
    row(Flag("*", "-r"), Lowered, RELEASE),
    row(Flag("*", "-v"), Unsupported, TERMINAL),
    row(Flag("bench", "--"), Lowered, PASSED),
    row(Flag("bench", "--all-targets"), Unsupported, BENCHES),
    row(Flag("bench", "--benches"), Unsupported, BENCHES),
    row(Flag("bench", "--bins"), Unsupported, BENCHES),
    row(Flag("bench", "--examples"), Unsupported, BENCHES),
    row(Flag("bench", "--lib"), Unsupported, BENCHES),
    row(Flag("bench", "--tests"), Unsupported, BENCHES),
    row(
        Flag("clippy", "--"),
        Unsupported,
        "`sr check` passes no word to Clippy, so lint levels go in `[lints]`",
    ),
    row(Flag("doc", "--document-private-items"), Lowered, SAME),
    row(Flag("doc", "--no-deps"), Lowered, SAME),
    row(Flag("doc", "--open"), Lowered, SAME),
    row(
        Flag("fmt", "--"),
        Unsupported,
        "`sr fmt` takes no such word, so its settings go in `rustfmt.toml`",
    ),
    row(Flag("new", "--lib"), Lowered, SAME),
    row(Flag("run", "--"), Lowered, PASSED),
    row(Flag("run", "--bin"), Lowered, SAME),
    row(Flag("run", "--example"), Lowered, SAME),
    row(Flag("test", "--"), Lowered, PASSED),
    row(Flag("test", "--all-targets"), Unsupported, TESTS),
    row(Flag("test", "--benches"), Unsupported, TESTS),
    row(Flag("test", "--bins"), Unsupported, TESTS),
    row(Flag("test", "--examples"), Unsupported, TESTS),
    row(Flag("test", "--lib"), Unsupported, TESTS),
    row(Flag("test", "--tests"), Unsupported, TESTS),
    // The configuration of Cargo: `.cargo/config.toml`.
    row(Config("alias.<name>"), Invocation, "run `<value>` in its place"),
    speed(Config("build.build-dir"), Facility, STORE),
    speed(
        Config("build.dep-info-basedir"),
        Unsupported,
        "subrosa writes no dep-info file into `target/`",
    ),
    speed(
        Config("build.incremental"),
        Facility,
        "subrosa compiles each first-party crate in an incremental slot where that wins",
    ),
    speed(
        Config("build.jobs"),
        Machine,
        "add `jobs = <value>` to the machine config file",
    ),
    row(Config("build.pipelining"), Unsupported, IGNORED),
    row(
        Config("build.profile"),
        Invocation,
        "each command builds with its own profile, or with the profile of `--profile <name>`",
    ),
    row(Config("build.rustc"), Unsupported, TOOLCHAIN),
    speed(Config("build.rustc-wrapper"), Facility, WRAPPER),
    speed(Config("build.rustc-workspace-wrapper"), Facility, WRAPPER),
    row(Config("build.rustdoc"), Unsupported, TOOLCHAIN),
    row(Config("build.rustdocflags"), FOR_DOCS, DOCS),
    row(Config("build.rustflags"), Lowered, FLAGS),
    row(
        Config("build.target"),
        Lowered,
        "the root `default-target` supplies the target when a command omits `--target`",
    ),
    speed(Config("build.target-dir"), Facility, STORE),
    row(
        Config("build.warnings"),
        Lowered,
        "subrosa takes the level of warnings only from the root `[lints]`",
    ),
    speed(
        Config("cache.auto-clean-frequency"),
        Facility,
        "subrosa sweeps its store in the bounds of the machine keys `store-size` and `store-free`",
    ),
    row(Config("cargo-new.email"), Unsupported, IGNORED),
    row(Config("cargo-new.name"), Unsupported, IGNORED),
    row(
        Config("cargo-new.vcs"),
        Unsupported,
        "`sr new` makes no repository: the version control of a project is the choice of its user",
    ),
    row(Config("credential-alias.<name>"), ONE_PROVIDER, PROVIDERS),
    row(Config("doc.browser"), FOR_DOCS, "`sr doc --open` reads only `BROWSER`"),
    row(Config("env.<name>"), Lowered, "the root `[env]`"),
    speed(
        Config("future-incompat-report.frequency"),
        Unsupported,
        "subrosa takes no key for the report of future incompatibilities",
    ),
    speed(
        Config("http.cainfo"),
        Machine,
        "add `tls-roots = <value>` to the machine config file",
    ),
    speed(
        Config("http.check-revoke"),
        Facility,
        "the verifier of the host checks revocation, with no fetch",
    ),
    speed(
        Config("http.debug"),
        Unsupported,
        "subrosa takes no key for the debug output of HTTP",
    ),
    speed(
        Config("http.low-speed-limit"),
        Facility,
        "subrosa ends a transfer that stalls",
    ),
    speed(
        Config("http.multiplexing"),
        Facility,
        "subrosa takes HTTP/2 where an origin offers it",
    ),
    speed(
        Config("http.proxy"),
        Machine,
        "set `https_proxy=<value>` in the environment of subrosa",
    ),
    speed(
        Config("http.proxy-cainfo"),
        Later("use a proxy of plain HTTP or of SOCKS5"),
        "subrosa speaks plain HTTP or SOCKS5 to a proxy, and TLS only with the origin",
    ),
    speed(Config("http.ssl-version"), Unsupported, "subrosa takes TLS 1.3 alone"),
    speed(
        Config("http.timeout"),
        Facility,
        "subrosa bounds a connect and its handshake at 30 s, and ends a transfer that stalls",
    ),
    speed(
        Config("http.user-agent"),
        Unsupported,
        "subrosa sends its own `user-agent`",
    ),
    row(
        Config("include"),
        Later("move the keys of each file that it names into the file that names it"),
        "the import reads no file that `include` names",
    ),
    row(Config("install.profile"), FOR_INSTALL, INSTALL),
    row(Config("install.root"), FOR_INSTALL, INSTALL),
    speed(
        Config("net.git-fetch-with-cli"),
        Facility,
        "subrosa fetches each git source with the `git` of the system",
    ),
    speed(
        Config("net.offline"),
        Machine,
        "add `offline = <value>` to the machine config file",
    ),
    speed(
        Config("net.retry"),
        Facility,
        "subrosa tries a failed request two more times",
    ),
    speed(
        Config("net.ssh.known-hosts"),
        Facility,
        "subrosa fetches each git source with the ssh settings of the user",
    ),
    row(Config("patch.<source>.<name>"), Lowered, ROOT_PATCH),
    row(
        Config("paths"),
        Changed,
        "it becomes a root `[patch]` path entry for each package at or below each path: a patch takes part in \
         resolution, and a path override did not",
    ),
    row(
        Config("profile.<name>.<key>"),
        Lowered,
        "subrosa takes a profile only from the root `subrosa.toml`",
    ),
    row(
        Config("registries.<name>.credential-provider"),
        Machine,
        "add `registries.<name>.credential-provider = <value>` to the machine config file",
    ),
    row(
        Config("registries.<name>.index"),
        Lowered,
        "subrosa names each registry in the root `[registries]`, with a sparse index",
    ),
    row(Config("registries.<name>.min-publish-age"), Lowered, PUBLISH_AGE),
    row(Config("registries.<name>.token"), Unsupported, TOKEN),
    row(
        Config("registries.crates-io.protocol"),
        Unsupported,
        "subrosa reads crates.io only through its sparse index",
    ),
    row(
        Config("registry.credential-provider"),
        Machine,
        "add `registries.crates-io.credential-provider = <value>` to the machine config file",
    ),
    row(
        Config("registry.default"),
        Invocation,
        "a package names its registry in its `publish`, and `sr publish --registry <name>` names one of two",
    ),
    row(Config("registry.global-credential-providers"), ONE_PROVIDER, PROVIDERS),
    row(Config("registry.global-min-publish-age"), Lowered, PUBLISH_AGE),
    row(Config("registry.index"), Unsupported, "Cargo rejects it"),
    row(Config("registry.token"), Unsupported, TOKEN),
    speed(
        Config("resolver.feature-unification"),
        Lowered,
        "the root `[policy] unify-exempt` selects the dependency features of the build",
    ),
    speed(
        Config("resolver.incompatible-publish-age"),
        Facility,
        "a resolve keeps each locked version, and `[[policy.allow.publish-age]]` exempts a registry",
    ),
    speed(
        Config("resolver.incompatible-rust-versions"),
        Facility,
        "`subrosa.lock` holds a `default` solution for the build toolchain and an `msrv` solution for each `rust-version`",
    ),
    speed(
        Config("resolver.lockfile-path"),
        Unsupported,
        "subrosa keeps `subrosa.lock` at the root",
    ),
    row(Config("source.<name>.branch"), Unsupported, GIT_SOURCE),
    row(
        Config("source.<name>.directory"),
        Changed,
        "it becomes the root `[vendor] dir`",
    ),
    row(Config("source.<name>.git"), Unsupported, GIT_SOURCE),
    row(
        Config("source.<name>.local-registry"),
        Changed,
        "it becomes the root `[vendor] dir`",
    ),
    row(
        Config("source.<name>.registry"),
        Machine,
        "add the machine key `index`, or `registries.<name>.mirror`, to the machine config file",
    ),
    row(
        Config("source.<name>.replace-with"),
        Machine,
        "add the machine key `index`, or `registries.<name>.mirror`, to the machine config file",
    ),
    row(Config("source.<name>.rev"), Unsupported, GIT_SOURCE),
    row(Config("source.<name>.tag"), Unsupported, GIT_SOURCE),
    row(
        Config("target.<platform>.<links>"),
        Unsupported,
        "subrosa runs each build script",
    ),
    row(Config("target.<platform>.ar"), Unsupported, IGNORED),
    row(
        Config("target.<platform>.linker"),
        Lowered,
        "the target linker selects the program for rustc and doctests",
    ),
    row(
        Config("target.<platform>.runner"),
        Changed,
        "it becomes `runner` in the `[target]` entry of its platform: `sr test` and `sr bench` start each \
         test through it, and its content keys the list of each test binary",
    ),
    row(Config("target.<platform>.rustdocflags"), FOR_DOCS, DOCS),
    row(Config("target.<platform>.rustflags"), Lowered, FLAGS),
    speed(
        Config("term.color"),
        Invocation,
        "subrosa takes the color of each run from `--color <when>`",
    ),
    speed(Config("term.hyperlinks"), Facility, TERMINAL),
    speed(Config("term.progress.term-integration"), Facility, TERMINAL),
    speed(Config("term.progress.when"), Facility, TERMINAL),
    speed(Config("term.progress.width"), Facility, TERMINAL),
    speed(Config("term.quiet"), Facility, TERMINAL),
    speed(Config("term.unicode"), Facility, TERMINAL),
    speed(Config("term.verbose"), Facility, TERMINAL),
    speed(
        Config("unstable.<name>"),
        Unsupported,
        "subrosa takes no flag of a nightly Cargo",
    ),
    speed(Config("unstable.bindeps"), Facility, "artifact needs are native"),
    speed(
        Config("unstable.build-std"),
        Later("keep Cargo for the builds that need it"),
        "subrosa builds no `std` from source",
    ),
    speed(Config("unstable.codegen-backend"), Lowered, NO_VALUE),
    speed(
        Config("unstable.feature-unification"),
        Lowered,
        "the root policy takes the active feature scope",
    ),
    speed(
        Config("unstable.gc"),
        Facility,
        "subrosa sweeps its store in the bounds of the machine keys `store-size` and `store-free`",
    ),
    // The variables that Cargo and rustup read, each but those that set a key of the configuration.
    row(Variable("BROWSER"), Contract, "`sr doc --open` reads it, as Cargo does"),
    row(
        Variable("CARGO"),
        Facility,
        "subrosa gives each action itself as `CARGO`",
    ),
    speed(
        Variable("CARGO_CACHE_RUSTC_INFO"),
        Facility,
        "subrosa keys each toolchain by its identity",
    ),
    row(
        Variable("CARGO_HOME"),
        Facility,
        "subrosa reads sparse crates.io archives from this directory and keeps each verified package in its store",
    ),
    speed(
        Variable("CARGO_INCREMENTAL"),
        Facility,
        "subrosa compiles each first-party crate in an incremental slot where that wins",
    ),
    speed(
        Variable("CARGO_LOG"),
        Unsupported,
        "subrosa logs each run with `--trace` and in its event log",
    ),
    row(
        Variable("HTTPS_PROXY"),
        Contract,
        "subrosa reads it, as curl reads it for Cargo",
    ),
    speed(
        Variable("HTTP_TIMEOUT"),
        Facility,
        "subrosa bounds a connect and its handshake at 30 s, and ends a transfer that stalls",
    ),
    row(
        Variable("RUSTFLAGS"),
        Unsupported,
        "subrosa does not read it, and a build stops when it asks for a check (SR4037): put each flag in the `rustflags` \
         of a profile",
    ),
    row(
        Variable("RUSTFMT"),
        Unsupported,
        "`sr fmt` has its own formatter, and `[format] engine = \"rustfmt\"` selects only the rustfmt of the toolchain",
    ),
    row(
        Variable("RUSTUP_TOOLCHAIN"),
        Unsupported,
        "subrosa takes the toolchain only from the root `[toolchain]` and from `subrosa.lock`",
    ),
    row(Variable("TERM"), Contract, "subrosa reads it, as Cargo does"),
    row(
        Variable("http_proxy"),
        Contract,
        "subrosa reads it, as curl reads it for Cargo",
    ),
    row(
        Variable("https_proxy"),
        Contract,
        "subrosa reads it, as curl reads it for Cargo",
    ),
    // The keys of `Cargo.toml`.
    row(Manifest("badges"), Unsupported, "crates.io shows no badges"),
    row(Manifest("bench.bench"), Unsupported, BENCHED),
    row(Manifest("bench.doc"), Unsupported, UNDOCUMENTED),
    row(Manifest("bench.doctest"), Unsupported, DOCTESTED),
    row(Manifest("bench.edition"), Lowered, NO_VALUE),
    row(Manifest("bench.harness"), Lowered, NO_VALUE),
    row(Manifest("bench.name"), Lowered, NO_VALUE),
    row(Manifest("bench.path"), Lowered, NO_VALUE),
    row(Manifest("bench.plugin"), Unsupported, PLUGIN),
    row(Manifest("bench.required-features"), Lowered, NO_VALUE),
    row(Manifest("bench.test"), Lowered, NO_VALUE),
    row(Manifest("bin.bench"), Unsupported, BENCHED),
    row(Manifest("bin.doc"), Lowered, NO_VALUE),
    row(Manifest("bin.doctest"), Unsupported, DOCTESTED),
    row(Manifest("bin.edition"), Lowered, NO_VALUE),
    row(Manifest("bin.harness"), Unsupported, HARNESS),
    row(Manifest("bin.name"), Lowered, NO_VALUE),
    row(Manifest("bin.path"), Lowered, NO_VALUE),
    row(Manifest("bin.plugin"), Unsupported, PLUGIN),
    row(Manifest("bin.required-features"), Lowered, NO_VALUE),
    row(Manifest("bin.test"), Lowered, NO_VALUE),
    row(Manifest("build-dependencies.<name>"), Lowered, NO_VALUE),
    row(Manifest("cargo-features"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.artifact"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.branch"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.default-features"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.features"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.git"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.lib"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.optional"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.package"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.path"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.registry"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.rev"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.tag"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.target"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.version"), Lowered, NO_VALUE),
    row(Manifest("dependencies.<name>.workspace"), Lowered, NO_VALUE),
    row(Manifest("dev-dependencies.<name>"), Lowered, NO_VALUE),
    row(Manifest("example.bench"), Unsupported, BENCHED),
    row(Manifest("example.crate-type"), Lowered, NO_VALUE),
    row(Manifest("example.doc"), Unsupported, UNDOCUMENTED),
    row(Manifest("example.doctest"), Unsupported, DOCTESTED),
    row(Manifest("example.edition"), Lowered, NO_VALUE),
    row(Manifest("example.harness"), Unsupported, HARNESS),
    row(Manifest("example.name"), Lowered, NO_VALUE),
    row(Manifest("example.path"), Lowered, NO_VALUE),
    row(Manifest("example.plugin"), Unsupported, PLUGIN),
    row(Manifest("example.required-features"), Lowered, NO_VALUE),
    row(Manifest("example.test"), Lowered, NO_VALUE),
    row(Manifest("features.<name>"), Lowered, NO_VALUE),
    row(Manifest("hints"), Unsupported, "subrosa takes no hint of a package"),
    row(Manifest("lib.bench"), Unsupported, BENCHED),
    row(Manifest("lib.crate-type"), Lowered, NO_VALUE),
    row(Manifest("lib.doc"), Lowered, NO_VALUE),
    row(Manifest("lib.doctest"), Lowered, NO_VALUE),
    row(Manifest("lib.edition"), Lowered, NO_VALUE),
    row(Manifest("lib.harness"), Unsupported, HARNESS),
    row(Manifest("lib.name"), Lowered, NO_VALUE),
    row(Manifest("lib.path"), Lowered, NO_VALUE),
    row(Manifest("lib.plugin"), Unsupported, PLUGIN),
    row(Manifest("lib.proc-macro"), Lowered, NO_VALUE),
    row(Manifest("lib.test"), Lowered, NO_VALUE),
    row(Manifest("lints.<tool>.<name>"), Lowered, NO_VALUE),
    row(Manifest("lints.workspace"), Lowered, NO_VALUE),
    row(Manifest("package.authors"), Unsupported, AUTHORS),
    row(Manifest("package.autobenches"), Lowered, NO_VALUE),
    row(Manifest("package.autobins"), Lowered, NO_VALUE),
    row(Manifest("package.autoexamples"), Lowered, NO_VALUE),
    row(Manifest("package.autolib"), Lowered, NO_VALUE),
    row(Manifest("package.autotests"), Lowered, NO_VALUE),
    row(Manifest("package.build"), Lowered, NO_VALUE),
    row(Manifest("package.categories"), Lowered, NO_VALUE),
    row(Manifest("package.default-run"), Lowered, NO_VALUE),
    row(Manifest("package.description"), Lowered, NO_VALUE),
    row(Manifest("package.documentation"), Lowered, NO_VALUE),
    row(Manifest("package.edition"), Lowered, NO_VALUE),
    row(Manifest("package.exclude"), Lowered, NO_VALUE),
    row(Manifest("package.homepage"), Lowered, NO_VALUE),
    row(Manifest("package.include"), Lowered, NO_VALUE),
    row(Manifest("package.keywords"), Lowered, NO_VALUE),
    row(Manifest("package.license"), Lowered, NO_VALUE),
    row(Manifest("package.license-file"), Lowered, NO_VALUE),
    row(Manifest("package.links"), Lowered, NO_VALUE),
    row(Manifest("package.metadata.<name>"), Lowered, NO_VALUE),
    row(Manifest("package.name"), Lowered, NO_VALUE),
    row(Manifest("package.publish"), Lowered, NO_VALUE),
    row(Manifest("package.readme"), Lowered, NO_VALUE),
    row(Manifest("package.repository"), Lowered, NO_VALUE),
    row(
        Manifest("package.resolver"),
        Changed,
        "native feature unification replaces the resolver of Cargo",
    ),
    row(Manifest("package.rust-version"), Lowered, NO_VALUE),
    row(Manifest("package.version"), Lowered, NO_VALUE),
    row(
        Manifest("package.workspace"),
        Facility,
        "the discovery of subrosa finds the root",
    ),
    row(
        Manifest("patch.<source>.<name>"),
        Later("point each dependency on the package at the patched source by hand"),
        "subrosa accepts path or git replacements for crates.io and configured registries. A patch for a git repository must point to a local directory",
    ),
    row(
        Manifest("patch.crates-io.<name>"),
        Lowered,
        "subrosa imports a `[patch]` of crates-io by a path or a git source only",
    ),
    row(
        Manifest("profile.<name>.build-override"),
        Lowered,
        "`[profile.<name>.host]` holds the settings of each build script, proc macro, and input of one",
    ),
    row(Manifest("profile.<name>.codegen-backend"), Lowered, PROFILE),
    row(Manifest("profile.<name>.codegen-units"), Lowered, PROFILE),
    row(Manifest("profile.<name>.debug"), Lowered, PROFILE),
    row(Manifest("profile.<name>.debug-assertions"), Lowered, PROFILE),
    row(
        Manifest("profile.<name>.incremental"),
        Facility,
        "subrosa compiles each first-party crate in an incremental slot where that wins",
    ),
    row(Manifest("profile.<name>.inherits"), Lowered, PROFILE),
    row(Manifest("profile.<name>.lto"), Lowered, PROFILE),
    row(Manifest("profile.<name>.opt-level"), Lowered, PROFILE),
    row(Manifest("profile.<name>.overflow-checks"), Lowered, PROFILE),
    row(
        Manifest("profile.<name>.package"),
        Lowered,
        "`[profile.<name>.packages.<name>]` holds the settings of a package, and `[profile.<name>.deps]` those of `*`",
    ),
    row(Manifest("profile.<name>.panic"), Lowered, PROFILE),
    row(
        Manifest("profile.<name>.rpath"),
        Unsupported,
        "native profiles have no `rpath`",
    ),
    row(
        Manifest("profile.<name>.rustflags"),
        Later("write its flags into the native `rustflags` of the profile by hand"),
        "the import does not write this unstable key of Cargo",
    ),
    row(
        Manifest("profile.<name>.split-debuginfo"),
        Lowered,
        "rustc takes the debug layout when the target supports it",
    ),
    row(Manifest("profile.<name>.strip"), Lowered, PROFILE),
    row(
        Manifest("profile.<name>.trim-paths"),
        Facility,
        "subrosa always remaps the paths of a build",
    ),
    row(
        Manifest("replace"),
        Changed,
        "a root `[patch]` participates in resolution. A legacy replacement only changes the source of one selected version",
    ),
    row(
        Manifest("target.<platform>.build-dependencies.<name>"),
        Lowered,
        NO_VALUE,
    ),
    row(Manifest("target.<platform>.dependencies.<name>"), Lowered, NO_VALUE),
    row(Manifest("target.<platform>.dev-dependencies.<name>"), Lowered, NO_VALUE),
    row(Manifest("test.bench"), Unsupported, BENCHED),
    row(Manifest("test.doc"), Unsupported, UNDOCUMENTED),
    row(Manifest("test.doctest"), Unsupported, DOCTESTED),
    row(Manifest("test.edition"), Lowered, NO_VALUE),
    row(Manifest("test.harness"), Lowered, NO_VALUE),
    row(Manifest("test.name"), Lowered, NO_VALUE),
    row(Manifest("test.path"), Lowered, NO_VALUE),
    row(Manifest("test.plugin"), Unsupported, PLUGIN),
    row(Manifest("test.required-features"), Lowered, NO_VALUE),
    row(Manifest("test.test"), Lowered, NO_VALUE),
    row(Manifest("workspace.default-members"), Lowered, NO_VALUE),
    row(Manifest("workspace.dependencies.<name>"), Lowered, NO_VALUE),
    row(Manifest("workspace.exclude"), Lowered, NO_VALUE),
    row(Manifest("workspace.lints.<tool>.<name>"), Lowered, NO_VALUE),
    row(Manifest("workspace.members"), Lowered, NO_VALUE),
    row(Manifest("workspace.metadata.<name>"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.authors"), Unsupported, AUTHORS),
    row(Manifest("workspace.package.categories"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.description"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.documentation"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.edition"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.exclude"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.homepage"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.include"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.keywords"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.license"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.license-file"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.publish"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.readme"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.repository"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.rust-version"), Lowered, NO_VALUE),
    row(Manifest("workspace.package.version"), Lowered, NO_VALUE),
    row(
        Manifest("workspace.resolver"),
        Changed,
        "native feature unification replaces the resolver of Cargo",
    ),
    // The toolchain file of rustup: `rust-toolchain.toml`.
    row(Toolchain("toolchain.channel"), Lowered, NO_VALUE),
    row(Toolchain("toolchain.components"), Lowered, NO_VALUE),
    row(
        Toolchain("toolchain.path"),
        Machine,
        "add `toolchains.<value>` to the machine config file",
    ),
    row(
        Toolchain("toolchain.profile"),
        Facility,
        "each toolchain that subrosa installs holds `cargo`, `rustfmt`, and `clippy`, and a command that needs \
         `rust-src` installs it",
    ),
    row(
        Toolchain("toolchain.targets"),
        Lowered,
        "`[toolchain] std`, whose standard libraries each view holds. `[toolchain] targets` closes the target set",
    ),
];
