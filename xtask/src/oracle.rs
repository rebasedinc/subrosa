//! `cargo xtask oracle [--plan-only] (--corpus | --large | --project NAME|DIR [--features LIST])...`: the ecosystem
//! oracle. Cargo is the reference for the build contract that crates.io crates expect. It is not a
//! compatibility target.
//!
//! Pinned Cargo builds project copies with original manifests, their `.cargo/config.toml`, and vendored registry
//! sources. Runs `build` and `build --tests` once each. This binary records rustc runs as `RUSTC_WRAPPER`. sr imports
//! and builds a copy with the registry dependencies of the project, as a user has it ([`sr_copy`]), with equal
//! requests. A toolchain [`shim`] copy of this binary records its rustc runs too. So both sides show what their build
//! scripts discovered. Each crate in each context is compared: crate types, edition, features, cfgs, check-cfg, externs
//! and renames, the [`PROFILE`] settings, the link arguments of build scripts, and the environment. Then each test
//! harness that both built runs, and each test must have one outcome on both sides.
//!
//! `--plan-only` compiles nothing and runs no build script. The compiles of subrosa come from `sr build
//! --plan`. The wrapper records each compile of Cargo and runs no rustc for it ([`PLAN_ONLY`]). So the same comparison
//! takes each part that both tools know before a build. A plan holds nothing that a build script prints: no cfg, no
//! variable, and no link argument of a build script. `--large` takes the projects that only this mode compares.
//!
//! `--worktree-paths` builds two checkouts with one store and checks the bytes of each reused output for the first checkout path.
//!
//! Some differences are subrosa semantics. The oracle explains differences from Cargo's requested-member unit graph and
//! the import report. Cargo unifies whole-build features, and gives proc-macro-member dependencies target features. It
//! builds the test of a proc macro on the host, as subrosa does. It gives a proc-macro member that the request names
//! the profile of the target, where subrosa gives each host unit the profile of the host in each request
//! (`plan::profile`). Scripts building through `$CARGO` are refused by subrosa (SR5011).
//! Their packages and linking crates build only with Cargo. On a Linux host, each host unit of rustix uses libc, so that
//! the tracer sees its calls (`plan::units`). [`KNOWN`] lists other explained differences and reasons.
//! Any other difference fails the command, and so does an entry of [`KNOWN`] that explains nothing.

use std::{
    borrow::{Borrow, Cow},
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::{Mutex, PoisonError},
};

use subrosa::format::{
    json::{Event, Reader, Writer},
    toml::edit::{self, Refused},
};
use subrosa::sys::rt::Runtime;

mod paths;

use crate::{
    bench::{self, Oracle},
    fixtures,
    run::{self, RustcVersion, named, read, step, write},
};

/// The directory where the wrapper records each rustc run. When it is set, this binary is the wrapper.
pub(crate) const RECORD: &str = "SUBROSA_ORACLE_RECORD";

/// Set for a plan-only build of Cargo: the wrapper records each compile, and runs no rustc for it ([`stub`]).
const PLAN_ONLY: &str = "SUBROSA_ORACLE_PLAN_ONLY";

/// The codegen options of a profile that the program or its debugger observes, as `-C` names them. The comparison
/// leaves out the options of build speed and file layout: `codegen-units`, `lto`, `incremental`, `embed-bitcode`, and
/// `split-debuginfo`. The caller checks explicit LTO-off for optimized units and all LTO options for named profiles.
const PROFILE: [&str; 6] = [
    "opt-level",
    "debuginfo",
    "debug-assertions",
    "overflow-checks",
    "panic",
    "strip",
];

/// A difference that subrosa keeps on purpose.
struct Known {
    /// The field, and each item of the field, that it covers.
    field: &'static str,
    items: &'static [&'static str],
    reason: &'static str,
    /// Whether the difference can come on this host. An entry of another host is never stale here.
    host: bool,
}

/// Each difference that subrosa keeps on purpose and the oracle cannot explain from evidence.
const KNOWN: &[Known] = &[
    Known {
        field: "env",
        items: &[
            "CARGO_PKG_AUTHORS",
            "CARGO_PKG_HOMEPAGE",
            "CARGO_PKG_README",
            "CARGO_PKG_LICENSE_FILE",
        ],
        reason: "subrosa keeps no authors, homepage, readme, or license file, so `env!` reads empty text",
        host: true,
    },
    Known {
        field: "manifest",
        items: &["subrosa.toml"],
        reason: "the manifest of a member is its `subrosa.toml` after `sr import`",
        host: true,
    },
    Known {
        field: "crate-type",
        items: &["cdylib", "staticlib"],
        reason: "subrosa compiles each crate type of a library as a unit of its own, and only when the request takes it \
                . Cargo gives each crate type of a library to one rustc",
        host: true,
    },
    Known {
        field: "linker",
        items: &["lld"],
        reason: "subrosa links each binary of a Linux GNU host with the lld of the toolchain. \
                 Cargo links with the `cc` of the system",
        host: cfg!(all(target_os = "linux", target_env = "gnu")),
    },
    Known {
        field: "linker",
        items: &["lld"],
        reason: "subrosa links each binary of an MSVC host with the lld of the toolchain: link.exe starts a \
                 telemetry child that opens sockets. Cargo links with link.exe",
        host: cfg!(target_env = "msvc"),
    },
    Known {
        field: "linker",
        items: &["clang"],
        reason: "subrosa links each binary of a macOS host through the `clang` of Xcode, with its SDK. Cargo \
                 links through the SIP `/usr/bin/cc`, which runs that `clang` and which the tracer cannot enter",
        host: cfg!(target_os = "macos"),
    },
    Known {
        field: "links",
        items: &[
            "-C link-arg=/MANIFEST:EMBED -C link-arg=/MANIFESTINPUT:<root>\\pkg\\windows\\Manifest.xml -C \
                  link-arg=/WX` against `-C link-arg=/MANIFEST:EMBED -C \
                  link-arg=/MANIFESTINPUT:<root>\\pkg/windows/Manifest.xml -C link-arg=/WX",
        ],
        reason: "a record of subrosa names the rest of a path after a symbol with `/`, and a process on Windows gets `\\` \
                . The build script of ripgrep joins `pkg/windows/Manifest.xml` to its directory, and \
                 Cargo gives the text as the script wrote it. Both name the same file",
        host: cfg!(windows),
    },
];

/// A test whose outcome under subrosa differs on purpose: the harness `package`/`krate`, and its test `test`, or each test
/// of the harness.
struct KnownTest {
    package: &'static str,
    krate: &'static str,
    test: Option<&'static str>,
    reason: &'static str,
}

/// Each test that runs Cargo, which subrosa does not answer.
const KNOWN_TESTS: &[KnownTest] = &[
    KnownTest {
        package: "clap",
        krate: "examples",
        test: None,
        reason: "the examples test of clap builds the examples with `cargo build` (trycmd), and subrosa answers no Cargo \
                 command",
    },
    KnownTest {
        package: "clap_complete",
        krate: "examples",
        test: None,
        reason: "the examples test of clap_complete builds the examples with `cargo build` (trycmd), and subrosa answers \
                 no Cargo command",
    },
    KnownTest {
        package: "xtask",
        krate: "xtask",
        test: Some("tidy::test"),
        reason: "the tidy test of rust-analyzer runs `cargo metadata` and checks each `.toml` file under `crates/`, \
                 which holds the `subrosa.toml` of each member after `sr import`",
    },
];

/// One crate in one context, as rustc receives it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Crate {
    package: String,
    name: String,
    /// The package-relative source of a harness. A library and an integration test can have the same compiler name.
    source: PathBuf,
    /// `test` for a test harness, or else the crate types.
    kind: String,
    host: bool,
    edition: String,
    features: BTreeSet<String>,
    cfgs: BTreeSet<String>,
    checks: BTreeSet<String>,
    /// Each extern: its name, and the crate and extension of its file.
    externs: BTreeSet<(String, String)>,
    /// Each option of [`PROFILE`] as `name=value`.
    profile: BTreeSet<String>,
    /// The LTO arguments in compiler order. A named-profile comparison checks them.
    lto: Vec<String>,
    /// Each `-L` but `dependency=`, `-l`, and `-C link-arg=`, in order: what build scripts discovered.
    links: Vec<String>,
    /// Selected linker: `lld` for `-B <gcc-ld>` plus `-fuse-ld=lld`, or MSVC `rust-lld.exe`.
    /// macOS Xcode uses `clang`.
    linker: Option<String>,
    /// The value of `-C metadata=`, which names the unit of subrosa.
    metadata: Option<String>,
    /// The build ABI variables, with machine values as `<root>`, `<vendor>`, or `<path>`.
    env: BTreeMap<String, String>,
}

impl Crate {
    /// The crate of the arguments of a compile. A crate on the target takes `--target`.
    fn of(args: &[String], env: BTreeMap<String, String>) -> Self {
        let mut krate = Self {
            package: env.get("CARGO_PKG_NAME").cloned().unwrap_or_default(),
            host: !args.iter().any(|arg| arg == "--target"),
            metadata: codegen(args, "metadata").map(str::to_owned),
            env,
            ..Self::default()
        };
        let (mut kinds, mut target) = (Vec::new(), None);
        let mut options = BTreeMap::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--target" => target = args.next().map(String::as_str),
                "--crate-name" => krate.name = args.next().cloned().unwrap_or_default(),
                "--crate-type" => kinds.extend(args.next().map(|kind| crate_type(kind).to_owned())),
                "--test" => kinds.push("test".to_owned()),
                "--cfg" => match args.next() {
                    Some(cfg) if cfg.starts_with("feature=") => drop(krate.features.insert(feature(cfg))),
                    Some(cfg) => drop(krate.cfgs.insert(cfg.clone())),
                    None => {}
                },
                "--check-cfg" => krate
                    .checks
                    .extend(args.next().into_iter().flat_map(|arg| check_cfgs(arg))),
                "--extern" => krate.externs.extend(args.next().map(|arg| extern_of(arg))),
                "-L" => match args.next() {
                    Some(path) if !path.starts_with("dependency=") => krate.links.push(format!("-L {path}")),
                    _ => {}
                },
                "-l" => krate.links.extend(args.next().map(|lib| format!("-l {lib}"))),
                "-C" => match args.next().map(String::as_str) {
                    // The lld of the toolchain as the MSVC linker, a machine path.
                    Some(value) if value.starts_with("linker=") && value.ends_with("rust-lld.exe") => {
                        krate.linker = Some("lld".to_owned());
                    }
                    // The `clang` of Xcode, a machine path.
                    Some(value) if value.starts_with("linker=") && value.ends_with("/clang") => {
                        krate.linker = Some("clang".to_owned());
                    }
                    Some(value)
                        if matches!(
                            value.split('=').next(),
                            Some("lto" | "linker-plugin-lto" | "embed-bitcode")
                        ) =>
                    {
                        krate.lto.push(value.to_owned());
                    }
                    Some(value) if PROFILE.contains(&value.split('=').next().unwrap_or(value)) => {
                        let (option, setting) = value.split_once('=').unwrap_or((value, ""));
                        options.insert(option, setting);
                    }
                    Some(value) => match value.strip_prefix("link-arg=") {
                        // The directory of the `gcc-ld` of the toolchain, a machine path, comes with `-fuse-ld=lld`.
                        Some(arg) if arg.starts_with("-B") && arg.ends_with("/bin/gcc-ld") => {}
                        Some("-fuse-ld=lld") => krate.linker = Some("lld".to_owned()),
                        Some(arg) => krate.links.push(format!("-C link-arg={arg}")),
                        None => {}
                    },
                    None => {}
                },
                _ => {
                    if let Some(edition) = arg.strip_prefix("--edition=") {
                        edition.clone_into(&mut krate.edition);
                    }
                }
            }
        }
        krate.kind = kinds.join(",");
        krate.profile = profile(&options, target);
        // Cargo can pass the metadata beside the linkable Rust library. Match only the metadata of the same product.
        let redundant: Vec<_> = krate
            .externs
            .iter()
            .filter_map(|(alias, file)| {
                let (stem, extension) = file.rsplit_once('.')?;
                matches!(extension, "rlib" | "dylib" | "so" | "dll").then(|| (alias.clone(), format!("{stem}.rmeta")))
            })
            .collect();
        for metadata in redundant {
            krate.externs.remove(&metadata);
        }
        krate
    }

    fn compare_target(&self, other: &Self) -> std::cmp::Ordering {
        self.source
            .cmp(&other.source)
            .then_with(|| self.env.get("CARGO_BIN_NAME").cmp(&other.env.get("CARGO_BIN_NAME")))
            .then_with(|| self.features.cmp(&other.features))
            .then_with(|| self.externs.cmp(&other.externs))
    }

    /// The crate in its context: the package, its version, whether it is local, the crate, its kind, and the role.
    fn key(&self) -> (String, String, bool, String, String, bool) {
        let version = self.env.get("CARGO_PKG_VERSION").cloned().unwrap_or_default();
        (
            self.package.clone(),
            version,
            self.member(),
            self.name.clone(),
            self.kind.clone(),
            self.host,
        )
    }

    /// Whether the crate is in a member: its manifest is in the root.
    fn member(&self) -> bool {
        self.manifest().is_some()
    }

    /// The path of the Cargo manifest of a member, relative to the root, as `sr import` reports it: with `/`, also on
    /// Windows.
    fn manifest(&self) -> Option<String> {
        let dir = self
            .env
            .get("CARGO_MANIFEST_DIR")?
            .strip_prefix("<root>")?
            .replace('\\', "/");
        match dir.strip_prefix('/') {
            Some(dir) => Some(format!("{dir}/Cargo.toml")),
            None => Some("Cargo.toml".to_owned()),
        }
    }
}

/// The checked names and values as independent facts. Rustc unions repeated declarations of one name.
fn check_cfgs(arg: &str) -> Vec<String> {
    let Some(inner) = arg.strip_prefix("cfg(").and_then(|rest| rest.strip_suffix(')')) else {
        return vec![arg.to_owned()];
    };
    let items = cfg_items(inner);
    let Some((last, preceding)) = items.split_last() else {
        return vec![arg.to_owned()];
    };
    let (names, values) = match last.strip_prefix("values(").and_then(|values| values.strip_suffix(')')) {
        Some(values) => (preceding, cfg_items(values)),
        None => (items.as_slice(), vec!["none()"]),
    };
    if names.is_empty() || names.iter().any(|name| name.contains(['(', ')', '"'])) {
        return vec![arg.to_owned()];
    }
    let mut facts = Vec::new();
    for name in names {
        if values.is_empty() {
            facts.push(format!("cfg({name}, values())"));
        }
        for &value in &values {
            facts.push(if value == "none()" {
                format!("cfg({name})")
            } else {
                format!("cfg({name}, values({value}))")
            });
        }
    }
    facts
}

/// Split a rustc list at commas outside strings and nested parentheses.
fn cfg_items(list: &str) -> Vec<&str> {
    let (mut items, mut start, mut depth, mut quoted, mut escaped) = (Vec::new(), 0, 0_u32, false, false);
    for (at, ch) in list.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth = depth.saturating_sub(1),
            ',' if !quoted && depth == 0 => {
                items.extend(list.get(start..at).map(str::trim).filter(|item| !item.is_empty()));
                start = at + 1;
            }
            _ => {}
        }
    }
    items.extend(list.get(start..).map(str::trim).filter(|item| !item.is_empty()));
    items
}

/// `feature="x"` as `x`.
fn feature(cfg: &str) -> String {
    cfg.trim_start_matches("feature=").trim_matches('"').to_owned()
}

/// Each option of [`PROFILE`] as `name=value`, from the `-C` options of a compile. An option that the compile does not
/// give takes the default of rustc for `target`, or for the host with none. Cargo gives an option only when its value
/// differs from that default, and subrosa gives each.
fn profile(options: &BTreeMap<&str, &str>, target: Option<&str>) -> BTreeSet<String> {
    let option = |name: &str, default: &'static str| options.get(name).copied().unwrap_or(default);
    // rustc reads a switch with no value, `y`, `yes`, `on`, and `true` as on.
    let switch = |name: &str, default: bool| {
        (options.get(name)).map_or(default, |value| matches!(*value, "" | "y" | "yes" | "on" | "true"))
    };
    let on = |on: bool| if on { "on" } else { "off" };
    let opt_level = option("opt-level", "0");
    let assertions = switch("debug-assertions", opt_level == "0");
    let debuginfo = match option("debuginfo", "0") {
        "none" => "0",
        "limited" => "1",
        "full" => "2",
        level => level,
    };
    [
        format!("opt-level={opt_level}"),
        format!("debuginfo={debuginfo}"),
        format!("debug-assertions={}", on(assertions)),
        format!("overflow-checks={}", on(switch("overflow-checks", assertions))),
        format!(
            "panic={}",
            options.get("panic").copied().unwrap_or_else(|| panic_of(target))
        ),
        format!("strip={}", option("strip", "none")),
    ]
    .into()
}

/// What a panic does in a compile for `target` with no `-C panic`, as `rustc --print cfg` names it. WebAssembly aborts.
fn panic_of(target: Option<&str>) -> &'static str {
    static ABORTS: Mutex<BTreeMap<String, bool>> = Mutex::new(BTreeMap::new());
    let aborts = target.is_some_and(|target| {
        let mut known = ABORTS.lock().unwrap_or_else(PoisonError::into_inner);
        *known.entry(target.to_owned()).or_insert_with(|| {
            run::probe("rustc", &["--print", "cfg", "--target", target])
                .is_ok_and(|cfg| cfg.lines().any(|fact| fact == "panic=\"abort\""))
        })
    });
    if aborts { "abort" } else { "unwind" }
}

/// `name=dir/lib<crate>-<hex>.<ext>` as the name and `<crate>.<ext>`, or `proc_macro` alone.
fn extern_of(arg: &str) -> (String, String) {
    let Some((name, path)) = arg.split_once('=') else {
        return (arg.to_owned(), String::new());
    };
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let (stem, extension) = file.rsplit_once('.').unwrap_or((file, ""));
    let stem = stem.rsplit_once('-').map_or(stem, |(stem, _)| stem);
    let stem = stem.strip_prefix("lib").unwrap_or(stem);
    (name.to_owned(), format!("{stem}.{extension}"))
}

/// A variable value with machine paths as `<root>`, `<vendor>`, `<out:PACKAGE>`, or `<path>`. `roots` gives each prefix. The
/// jobserver of each tool is `<jobserver>`, and `CARGO` is `<cargo>`.
fn value(name: &str, value: &mut String, roots: &[(&str, &str)]) {
    let symbol = match name {
        "OUT_DIR" | "CARGO_TARGET_TMPDIR" => "<path>",
        _ if name.starts_with("CARGO_BIN_EXE_") => "<path>",
        "CARGO_MAKEFLAGS" => "<jobserver>",
        "CARGO" => "<cargo>",
        _ => return replace_paths(value, roots),
    };
    symbol.clone_into(value);
}

/// Rewrites paths in an argument or environment value. Most compiler variables contain no path.
fn replace_paths(value: &mut String, roots: &[(&str, &str)]) {
    if value.contains(['/', '\\']) {
        for &(prefix, symbol) in roots {
            if value.contains(prefix) {
                *value = value.replace(prefix, symbol);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Build,
    Test,
}

impl Request {
    const fn name(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Test => "test",
        }
    }
}

/// Binary held by the parent compatibility run for all its crate comparisons.
pub(crate) const BINARY: &str = "SUBROSA_ORACLE_BINARY";

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    const USAGE: &str = "usage: cargo xtask oracle [--plan-only | --worktree-paths] [--profile NAME] (--corpus | --large | --project NAME|DIR [--features \
                         LIST])... [--work DIR]";
    // Each project, and the features that both tools enable in it: hyper builds its tests only with `full`.
    let mut projects = Vec::new();
    let mut work = env::temp_dir().join("sr-oracle");
    let mut profile = None;
    let plan_only = args.iter().any(|arg| arg == "--plan-only");
    let paths = args.iter().any(|arg| arg == "--worktree-paths");
    if paths && plan_only {
        return Err(USAGE.to_owned());
    }
    // An entry of KNOWN that one project needs is unused in each other, so only the whole corpus finds a stale one. A
    // plan holds no part that a build script prints, so a plan-only run judges no entry stale.
    let whole = !plan_only && args.iter().any(|arg| arg == "--corpus");
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        // A project of the oracle corpus, checked out at its pin with its lockfile, and its features. A build fetches
        // with the toolchain of the project (`bench::prepare`). A plan-only run installs no toolchain: the vendoring
        // fetches each source.
        let corpus = |project: &bench::Project, features: &[&str]| -> Result<(PathBuf, Option<String>, bool), String> {
            let dir = match plan_only || paths {
                true => bench::checkout(project.name)?,
                false => bench::prepare(project.name)?.0,
            };
            Ok((dir, (!features.is_empty()).then(|| features.join(",")), true))
        };
        let all = || bench::CORPUS.iter().chain(bench::LARGE);
        match arg.as_str() {
            "--plan-only" | "--worktree-paths" => continue,
            "--large" if !plan_only => return Err(format!("`--large` takes `--plan-only`\n{USAGE}")),
            "--corpus" | "--large" => {
                for project in all() {
                    match (arg.as_str(), project.oracle) {
                        ("--corpus", Oracle::Build(features)) | ("--large", Oracle::Plan(features)) => {
                            projects.push(corpus(project, features)?);
                        }
                        _ => {}
                    }
                }
                continue;
            }
            _ => {}
        }
        let value = args.next().ok_or_else(|| format!("`{arg}` needs a value"))?;
        let named = all().find(|project| project.name == value);
        match (
            arg.as_str(),
            named.map(|project| (project, project.oracle)),
            projects.last_mut(),
        ) {
            ("--project", Some((project, Oracle::Build(features))), _) => projects.push(corpus(project, features)?),
            ("--project", Some((project, Oracle::Plan(features))), _) if plan_only => {
                projects.push(corpus(project, features)?);
            }
            ("--project", Some((_, Oracle::Plan(_))), _) => {
                return Err(format!(
                    "the oracle compares only the plan of `{value}`: add `--plan-only`"
                ));
            }
            // A name of no corpus project is a directory, which must exist: else each step fails on a cause that
            // names no project.
            ("--project", _, _) if Path::new(value).is_dir() => projects.push((PathBuf::from(value), None, false)),
            ("--project", _, _) => {
                return Err(format!(
                    "`{value}` is no project of the oracle corpus and no directory\n{USAGE}"
                ));
            }
            ("--features", _, Some((_, features, _))) => *features = Some(value.clone()),
            ("--work", _, _) => work = PathBuf::from(value),
            ("--profile", _, _) => profile = Some(value.as_str()),
            _ => return Err(format!("unexpected flag `{arg}`\n{USAGE}")),
        }
    }
    if projects.is_empty() {
        return Err(USAGE.to_owned());
    }
    // A link in the path of the work directory, as `/var` in the temporary directory of macOS, gives each path two
    // names, and a tool can give either. So the oracle gives each tool the real path.
    fs::create_dir_all(&work).map_err(named(&work))?;
    let work = fs::canonicalize(&work).map_err(named(&work))?;
    let sr = match env::var_os(BINARY) {
        Some(binary) => PathBuf::from(binary),
        None => run::build_sr("build subrosa")?,
    };
    if paths {
        for (project, features, corpus) in projects {
            paths::check(&sr, &project, &work, features.as_deref(), profile, corpus)?;
        }
        return Ok(());
    }
    let host = RustcVersion::host()?;
    let mut used = vec![false; KNOWN.len()];
    let mut used_tests = vec![false; KNOWN_TESTS.len()];
    let mut unexplained = 0;
    for (project, features, _) in &projects {
        let name = project
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let work = work.join(&name);
        let cargo = cargo_copy(project, &work.join("cargo"))?;
        let (plan_root, report) = sr_copy(project, &work.join("sr"), &sr)?;
        let inactive = inactive_build_scripts(&cargo)?;
        let resolver = resolver_control(&cargo, report.contains("the default `resolver = \"1\"`"))?;
        let features: Vec<&str> = features
            .iter()
            .flat_map(|list| ["--features", list.as_str()])
            .chain(profile.into_iter().flat_map(|name| ["--profile", name]))
            .collect();
        let mut library_roots = BTreeSet::new();
        let mut library_profiles = BTreeSet::new();
        let mut libraries = features.clone();
        libraries.push("--lib");
        for request in [Request::Build, Request::Test] {
            eprintln!("── {name} {} {}", request.name(), features.join(" "));
            // The plan and the build use one toolchain, so they give each unit one ID.
            let records = work.join(format!("sr-records-{}", request.name()));
            fs::remove_dir_all(&records).unwrap_or_default();
            fs::create_dir_all(&records).map_err(named(&records))?;
            let toolchain = recording_toolchain(&work, &records)?;
            let sr = (sr.as_path(), toolchain.as_slice());
            let mut plan = plan(sr, &plan_root, &work.join("store"), request, &features)?;
            // A plan-only run keeps the planned compiles. No crate fails in it on either side.
            let failed = match plan_only {
                true => Names::new(),
                false => sr_build(sr, &plan_root, (&work, &records), (request, &features), &mut plan)?,
            };
            let (recorded, failed_cargo) = cargo_build(&cargo, &work, &host, (request, plan_only), &features)?;
            let units = || graph(&cargo, Some(&host), request, &plan.members, &features);
            let mut planned = units()?;
            let untargeted = graph(&cargo, None, request, &plan.members, &features)?;
            planned.untargeted.extend(
                (untargeted.crates.iter())
                    .flat_map(|(key, units)| units.iter().map(move |unit| (key.clone(), unit.debug.clone()))),
            );
            // One control graph of Cargo, for the target of the oracle and for no target, which resolves as subrosa
            // does: with resolver 2 for a project of resolver 1, and with the build dependencies of a package with a
            // build script only ([`Graph::control`]).
            if resolver.is_some() || !inactive.is_empty() {
                let both =
                    || -> Result<_, String> { Ok((units()?, graph(&cargo, None, request, &plan.members, &features)?)) };
                let edges = || match inactive.is_empty() {
                    true => both(),
                    false => without_build_edges(&cargo, &inactive, both),
                };
                let control = match &resolver {
                    Some((original, edited)) => {
                        let file = cargo.join("Cargo.toml");
                        fs::write(&file, edited).map_err(|e| e.to_string())?;
                        let result = edges();
                        fs::write(&file, original).map_err(|e| e.to_string())?;
                        result?
                    }
                    None => edges()?,
                };
                planned.control(control, &untargeted);
            }
            // Cargo gives a proc-macro member that the request names the profile of the target, and builds it once
            // more in the profile of the host for each member that uses it. A request without it shows that unit: the
            // request of the run, then the other request, which reaches a member that only a test uses, or one that
            // only a library without tests uses.
            let macros: BTreeSet<String> = (planned.crates.keys())
                .filter(|key| key.3 == "proc-macro" && plan.members.contains(&key.0))
                .map(|key| key.0.clone())
                .collect();
            let users: BTreeSet<String> = plan.members.difference(&macros).cloned().collect();
            // A proc macro runs as a library on the host. Its own test harness can give a dependency the target profile.
            if library_roots != macros {
                library_profiles.clear();
                if !macros.is_empty() {
                    let build = graph(&cargo, None, Request::Build, &macros, &libraries)?;
                    library_profiles.extend(
                        build
                            .crates
                            .into_iter()
                            .flat_map(|(key, units)| units.into_iter().map(move |unit| (key.clone(), unit.debug))),
                    );
                }
            }
            let other = match request {
                Request::Build => Request::Test,
                Request::Test => Request::Build,
            };
            for request in [request, other].into_iter().filter(|_| !macros.is_empty()) {
                let used = graph(&cargo, None, request, &users, &features)?;
                for (key, units) in (used.crates.into_iter()).filter(|(key, _)| macros.contains(&key.0)) {
                    planned.macros.entry(key.clone()).or_insert(units.len());
                    (planned.untargeted).extend(units.into_iter().map(|unit| (key.clone(), unit.debug)));
                }
            }
            library_roots = macros;
            let (differences, varied) = compare(
                &recorded,
                (&plan, request, profile.is_some()),
                (&planned, &library_profiles),
                &report,
                &mut used,
            );
            // A crate that fails with Cargo on this host fails with subrosa too. A crate that fails only with subrosa links a crate
            // whose features `compare` explained: Cargo unifies them over its build (the tests of tokio-util).
            let unified = |name: &String| {
                linked(&name.replace('-', "_"), &recorded)
                    .iter()
                    .any(|name| varied.contains(*name))
            };
            let only_sr: Names = failed
                .difference(&failed_cargo)
                .filter(|name| !unified(name) && !plan.refused.contains(*name))
                .cloned()
                .collect();
            if !only_sr.is_empty() || !failed_cargo.is_subset(&failed) {
                eprintln!("   crates that fail: {failed:?} in subrosa, {failed_cargo:?} in Cargo");
                unexplained += 1;
            } else if !failed.is_empty() {
                eprintln!(
                    "   crates that fail: {failed:?} in subrosa (also in Cargo, a crate that it links has other features, or its \
                     build script builds through `$CARGO`)"
                );
            }
            unexplained += differences;
            if request == Request::Test && !plan_only {
                let in_sr = harnesses(
                    &record_files(&[records.as_path(), &work.join("sr-store/out")])?,
                    &failed,
                )?;
                let in_cargo = harnesses(&record_files(&[&work.join("records-test")])?, &failed_cargo)?;
                let replaced = (report.as_str(), plan_root.as_path());
                unexplained += outcomes(&in_sr, &in_cargo, (&recorded, &varied, replaced), &mut used_tests)?;
            }
        }
    }
    // A plan-only run runs no test.
    let tests = (KNOWN_TESTS.iter().zip(&used_tests)).filter(|(_, used)| !plan_only && !**used);
    let unused: Vec<&str> = (KNOWN.iter().zip(&used))
        .filter(|(known, used)| known.host && !**used)
        .map(|(known, _)| known.reason)
        .chain(tests.map(|(known, _)| known.reason))
        .collect();
    // A run of some projects names each unused entry, so a caller can find the entries that no run used.
    for reason in &unused {
        eprintln!("stale entry of KNOWN: {reason}");
    }
    let stale = if whole { unused.len() } else { 0 };
    if unexplained > 0 || stale > 0 {
        return Err(format!("{unexplained} differences unexplained, {stale} entries stale"));
    }
    eprintln!("each difference is explained");
    Ok(())
}

fn crate_source(args: &[String]) -> Option<&Path> {
    args.iter()
        .find(|arg| arg.ends_with(".rs") && !arg.starts_with('-'))
        .map(Path::new)
}

/// Tool test harnesses keyed by package, crate, and package-relative root source path. Gives each compiled file and
/// its package directory. A library and a binary can share a crate name.
type Harnesses = BTreeMap<(String, String, PathBuf), (PathBuf, PathBuf)>;

/// The test harnesses that a tool compiled, from the rustc runs of `records`, each that its compile wrote. Cargo puts
/// its extra file name into the file name.
fn harnesses(records: &[PathBuf], failed: &Names) -> Result<Harnesses, String> {
    let mut found = BTreeMap::new();
    for path in records {
        let record = Json::parse(&read(path)?)?;
        let args = record.get("args").texts();
        let env = variables(&record);
        let package = (env.get("CARGO_PKG_NAME")).zip(env.get("CARGO_MANIFEST_DIR"));
        // The root source file: relative to the directory of the rustc run, or absolute.
        let cwd = Path::new(record.get("cwd").text());
        let source = crate_source(&args).map(|source| cwd.join(source));
        if let (true, Some(name), Some(out), Some((package, dir)), Some(source)) = (
            args.iter().any(|arg| arg == "--test"),
            after(&args, "--crate-name"),
            after(&args, "--out-dir"),
            package,
            source,
        ) {
            let extra = codegen(&args, "extra-filename").unwrap_or_default();
            let file = cwd.join(out).join(format!("{name}{extra}{}", env::consts::EXE_SUFFIX));
            let source = source.strip_prefix(dir).unwrap_or(&source).to_owned();
            // A compile that failed wrote no harness: the failed crates compare it (rusqlite with no SQLite).
            if file.is_file() {
                found.insert((package.clone(), name.to_owned(), source), (file, PathBuf::from(dir)));
            } else if !failed.contains(&normal_name(name)) && !failed.contains(&normal_name(package)) {
                return Err(format!(
                    "test harness `{}` is missing after its compile",
                    file.display()
                ));
            }
        }
    }
    Ok(found)
}

/// Runs each test harness that both tools built, in the directory of its package, and compares the outcomes of each
/// test. A harness that subrosa did not build is a difference of its compile, which `compare` names.
/// A pair whose outcomes differ runs two times more. A test differs when each tool gives it the same outcomes in each
/// run, and the two tools give it other outcomes. A test whose outcomes move between the runs of one tool is flaky.
/// A harness with no complete report of libtest compares by its end ([`Tested`]). Harness differences
/// linking `varied` crates inherit feature explanations from `compare`. Cargo's whole-build unification can expose
/// other crates, such as rustls with two crypto providers. So is a test of `KNOWN_TESTS`, which marks its entry in
/// `used`. So is a trybuild test that passes under Cargo, and that a `ui` crate of the import `report` replaces
/// (SR3004): `sr test` runs no such test, and compiles each case as a unit of the plan, which `compare` compares. The
/// report names the file of the test from `root`, the root of the copy of subrosa. Returns the count of the other
/// differences that repeat.
fn outcomes(
    sr: &Harnesses,
    cargo: &Harnesses,
    (crates, varied, (report, root)): (&[Crate], &BTreeSet<String>, (&str, &Path)),
    used: &mut [bool],
) -> Result<usize, String> {
    let canonical = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let root = canonical(root);
    // A proc-macro test can link the shared standard library. Both tools use the same host compiler.
    let libdir = run::probe("rustc", &["--print", "target-libdir"])?;
    let (variable, paths) = subrosa::exec::libraries(vec![PathBuf::from(libdir.trim())], |key| env::var_os(key));
    let path = env::join_paths(paths).map_err(|error| error.to_string())?;
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    let test = |file: &Path, dir: &Path| results(&runtime, file, dir, (variable, &path));
    let (mut tests, mut pairs, mut flaky, mut differences) = (0, 0, 0, 0);
    for (key, (file, dir)) in cargo {
        let Some((sr_file, sr_dir)) = sr.get(key) else {
            continue;
        };
        pairs += 1;
        let run = || -> Result<_, String> { Ok((test(sr_file, sr_dir)?, test(file, dir)?)) };
        let mut runs = vec![run()?];
        if runs[0].0 != runs[0].1 {
            runs.extend([run()?, run()?]);
        }
        let (in_sr, in_cargo) = &runs[0];
        tests += in_cargo.len();
        let explained = linked(&key.1, crates).iter().any(|name| varied.contains(*name));
        // The file of the harness from the root, as the import report names it.
        let named = canonical(sr_dir).strip_prefix(&root).map(|dir| dir.join(&key.2));
        let named = named
            .unwrap_or_else(|_| key.2.clone())
            .to_string_lossy()
            .replace('\\', "/");
        let prefix = format!("warning[SR3004]: {named}: the trybuild test `");
        let replaced: Vec<&str> = (report.lines())
            .filter_map(|line| line.strip_prefix(&prefix)?.split_once("` is not imported as written"))
            .map(|(test, _)| test)
            .collect();
        let names: BTreeSet<&String> = in_sr.keys().chain(in_cargo.keys()).collect();
        for name in names {
            let (sr, cargo) = (in_sr.get(name), in_cargo.get(name));
            if sr == cargo {
                continue;
            }
            let outcome =
                |outcomes: Option<&Vec<String>>| outcomes.map_or_else(|| "absent".to_owned(), |all| all.join(", "));
            // The empty name holds the end of a harness with no complete report.
            let test = match name.is_empty() {
                true => "end of the harness".to_owned(),
                false => format!("test `{name}`"),
            };
            let place = format!("{}/{} ({}) {test}", key.0, key.1, key.2.display());
            if !runs.iter().all(|(a, b)| (a.get(name), b.get(name)) == (sr, cargo)) {
                let each = |of: fn(&(Tested, Tested)) -> &Tested| {
                    let outcomes: Vec<String> = runs.iter().map(|run| outcome(of(run).get(name))).collect();
                    outcomes.join("; ")
                };
                eprintln!(
                    "   {place}: flaky, [{}] in subrosa, [{}] in Cargo",
                    each(|run| &run.0),
                    each(|run| &run.1)
                );
                flaky += 1;
                continue;
            }
            let by_ui = cargo.is_some_and(|outcomes| *outcomes == ["ok"]) && replaced.contains(&name.as_str());
            let known = KNOWN_TESTS.iter().position(|known| {
                (known.package, known.krate) == (key.0.as_str(), key.1.as_str())
                    && known.test.is_none_or(|test| test == name.as_str())
            });
            if let Some(at) = known {
                used[at] = true;
            }
            let note = match known {
                Some(at) => format!(" ({})", KNOWN_TESTS[at].reason),
                None if explained => " (a crate that it links has other features)".to_owned(),
                None if by_ui => " (a `ui` crate of the import replaces the trybuild test)".to_owned(),
                None => String::new(),
            };
            eprintln!(
                "   {place}: {} in subrosa, {} in Cargo{note}",
                outcome(sr),
                outcome(cargo)
            );
            differences += usize::from(!explained && !by_ui && known.is_none());
        }
    }
    eprintln!(
        "   {tests} tests of {pairs} paired harnesses ({} from subrosa, {} from Cargo): {differences} outcomes differ, {flaky} flaky tests",
        sr.len(),
        cargo.len()
    );
    Ok(differences)
}

/// The name of each crate that the crate `name` links in the build of Cargo, `name` too, through the externs of each.
fn linked<'c>(name: &'c str, crates: &'c [impl Borrow<Crate>]) -> BTreeSet<&'c str> {
    let (mut pending, mut seen) = (vec![name], BTreeSet::new());
    while let Some(name) = pending.pop() {
        if seen.insert(name) {
            let externs = crates
                .iter()
                .map(Borrow::borrow)
                .filter(|krate| krate.name == name)
                .flat_map(|krate| &krate.externs);
            pending.extend(externs.map(|(_, file)| file.split('.').next().unwrap_or(file)));
        }
    }
    seen
}

/// What one run of a test harness gave: the outcomes of each test, by name, sorted. A harness can report one name two
/// times: bytesize 2.7.0 puts `#[test]` on a function in `quickcheck!`, which makes a test of it too. A harness with no
/// complete report of libtest has its end under the empty name: its exit, the count of each outcome, and its suite
/// event. criterion 0.8.2 parses the arguments of the harness in a test and exits with code 2, under each tool.
type Tested = BTreeMap<String, Vec<String>>;

/// The outcomes in the JSON events `log` of a libtest harness that ended as `ended`, with whether it exited with code 0
/// (`passed`) or with the code 101 of a failed test (`failed`). The suite totals must account for each outcome.
fn tested(log: impl std::io::BufRead, ended: &str, (passed, failed): (bool, bool)) -> Result<Tested, String> {
    let mut found = Tested::new();
    let mut suite = None;
    for line in log.split(b'\n') {
        let line = line.map_err(|e| e.to_string())?;
        let line = String::from_utf8_lossy(&line);
        // A child of a test can print a partial line before libtest writes its event.
        let Some(event) = line.find(r#"{ "type": "#).and_then(|at| line.get(at..)) else {
            continue;
        };
        let Ok(event) = Json::parse(event) else { continue };
        let outcome = event.get("event").text();
        match (event.get("type").text(), outcome) {
            ("test", "ok" | "failed" | "ignored") => {
                found
                    .entry(event.get("name").text().to_owned())
                    .or_default()
                    .push(outcome.to_owned());
            }
            ("suite", "ok" | "failed") => {
                let counts = ["passed", "failed", "ignored"].map(|key| event.get(key).number());
                suite = Some((outcome == "ok", counts));
            }
            _ => {}
        }
    }
    found.values_mut().for_each(|outcomes| outcomes.sort_unstable());
    let counts = ["ok", "failed", "ignored"].map(|state| {
        found
            .values()
            .flatten()
            .filter(|outcome| outcome.as_str() == state)
            .count() as u64
    });
    if !(passed || failed) || suite != Some((passed, counts)) {
        let end = format!("no complete libtest report ({ended}, outcomes {counts:?}, suite {suite:?})");
        found.insert(String::new(), vec![end]);
    }
    Ok(found)
}

/// Runs the nightly libtest harness `file` in `dir` and reads its final JSON events ([`tested`]).
fn results(runtime: &Runtime, file: &Path, dir: &Path, libraries: (&str, &OsStr)) -> Result<Tested, String> {
    use subrosa::sys::process::{self, ProcessSpec, Status};

    let run = || -> Result<_, String> {
        let command = &mut Command::new(file);
        command
            .args(["-Z", "unstable-options", "--format", "json"])
            .current_dir(dir)
            .env(libraries.0, libraries.1)
            .env("CARGO_MANIFEST_DIR", dir);
        let spec = ProcessSpec {
            deadline: Some(std::time::Duration::from_secs(600)),
            stdout: true,
            terminal: false,
            ..crate::lab::spec(command)
        };
        let ran = runtime
            .run(async |runtime| {
                let token = runtime.tokens().acquire().await?;
                process::run(runtime, &spec, &token, std::future::pending(), |_| {}).await
            })
            .map_err(|e| e.to_string())?;
        let log = ran.stdout.reader().map_err(|e| e.to_string())?;
        let codes = (ran.status == Status::Exited(0), ran.status == Status::Exited(101));
        tested(std::io::BufReader::new(log), &ran.status.ended(spec.deadline), codes)
    };
    run().map_err(|error| format!("test harness `{}`: {error}", file.display()))
}

/// The file of the configuration of Cargo of the project copy `copy`, and its text with no `build.target`. Both tools
/// build for the host. The oracle names the host as the target of each build of Cargo, so the graph of Cargo with no
/// target is that of the host only without the key. `sr import` takes the key as the `default-target` of each
/// `sr build` (crossterm_winapi, wasm-streams).
fn host_config(copy: &Path) -> Result<(PathBuf, String), String> {
    // Cargo reads the legacy `config` before `config.toml`.
    let legacy = copy.join(".cargo/config");
    let file = if legacy.is_file() {
        legacy
    } else {
        copy.join(".cargo/config.toml")
    };
    let config = match file.is_file() {
        true => read(&file)?,
        false => String::new(),
    };
    match edit::remove(&config, &["build"], "target") {
        Ok(edited) => Ok((file, edited)),
        Err(Refused::Absent) => Ok((file, config)),
        Err(refused) => Err(format!("{}: `build.target` stays: {refused:?}", file.display())),
    }
}

/// The copy that Cargo builds: the project with its own manifests and configuration, and the vendored registry as its
/// source. `sr import` reads the configuration of the root too.
fn cargo_copy(project: &Path, out: &Path) -> Result<PathBuf, String> {
    let copy = fixtures::export(project, out)?;
    // The sources of each Git package come from the vendored copies too, as in the copy of subrosa.
    let sources = fixtures::vendor_sources(&copy, &out.join("vendor"))?;
    let (file, mut config) = host_config(&copy)?;
    writeln!(config, "\n{sources}").unwrap_or_default();
    write(&file, config)?;
    // A build of Cargo leaves `target/` in the root of its project, and a test can write there (sysinfo). The oracle
    // gives Cargo another target directory, so the copy takes an empty one.
    let target = copy.join("target");
    fs::create_dir_all(&target).map_err(named(&target))?;
    prepare_home(&copy)?;
    Ok(copy)
}

/// Creates a private Cargo configuration beside the project. Only downloaded packages and Git sources are shared.
pub(crate) fn prepare_home(copy: &Path) -> Result<(), String> {
    let (home, user) = (home(copy), env::var_os("CARGO_HOME").map(PathBuf::from));
    let user = (user.or_else(|| env::home_dir().map(|dir| dir.join(".cargo")))).ok_or("no home of Cargo")?;
    // The home keeps no record of the use of the caches that it links, so Cargo cleans none of them. A variable would
    // reach each rustc run, and the oracle compares those.
    let clean = "[cache]\nauto-clean-frequency = \"never\"\n";
    write(home.join("config.toml"), clean)?;
    for cache in ["registry", "git"]
        .map(|cache| user.join(cache))
        .iter()
        .filter(|cache| cache.is_dir())
    {
        link(cache, &home.join(cache.file_name().unwrap_or_default())).map_err(named(cache))?;
    }
    Ok(())
}

/// The home of Cargo for the Cargo copy `copy`, beside it.
fn home(copy: &Path) -> PathBuf {
    copy.with_file_name("home")
}

/// A command of the pinned Cargo in the Cargo copy `copy`. It reads the configuration of the project, as `sr import`
/// does, and not that of the user: its home is [`home`]. No `RUSTFLAGS` and no variable of Cargo of this process reach
/// it.
pub(crate) fn cargo_in(copy: &Path, args: &[&str]) -> Command {
    let mut cargo = run::cargo_in(copy, args);
    // `cargo xtask` runs under Cargo, so this process holds the build variables of xtask.
    for (name, _) in env::vars_os() {
        let name = name.to_string_lossy();
        if name == "CARGO" || name.starts_with("CARGO_") {
            cargo.env_remove(&*name);
        }
    }
    cargo.env_remove("RUSTFLAGS").env("CARGO_HOME", home(copy));
    cargo
}

/// Selects the corpus compiler before import translates the profile defaults.
fn select_channel(tree: &Path, channel: &str) -> Result<(), String> {
    let file = tree.join("rust-toolchain");
    write(&file, channel)
}

/// The copy that subrosa plans, after `sr import` with the pinned toolchain, and the import report. The copy keeps the
/// registry dependencies and the lock of the project, as a user has them, so a test that runs Cargo sees the packages
/// of a registry. subrosa reads each archive of the lock by its checksum from the Cargo home, where the vendoring of
/// the copy of Cargo puts it ([`cargo_copy`]), else from its registry.
fn sr_copy(project: &Path, out: &Path, sr: &Path) -> Result<(PathBuf, String), String> {
    let copy = fixtures::export(project, out)?;
    let (file, config) = host_config(&copy)?;
    if file.is_file() {
        write(&file, config)?;
    }
    let channel = run::pinned_toolchain()?.channel;
    select_channel(&copy, &channel)?;
    let sysroot = run::probe("rustc", &["--print", "sysroot"])?;
    let output = Command::new(sr)
        .args([
            "--set",
            &format!("toolchains.{channel}={sysroot}"),
            "--set",
            "dist=",
            "import",
        ])
        .current_dir(&copy)
        .output()
        .map_err(|error| format!("sr import: {error}"))?;
    let report = String::from_utf8_lossy_owned(output.stderr);
    if !output.status.success() {
        return Err(format!("sr import failed:\n{report}"));
    }
    Ok((copy, report))
}

/// sr build data: the planned compiles, or the recorded ones after a build, requested members, and the roles of the
/// units of each compile.
struct Plan {
    crates: Vec<Crate>,
    members: BTreeSet<String>,
    /// Whether each unit whose compile has the `-C metadata` of the key is on the host. A host library and its twin on
    /// the target have one invocation, so the build runs one compile for both.
    hosts: BTreeMap<String, BTreeSet<bool>>,
    /// Each package whose build script ran `$CARGO` and went on (SR5011).
    cases: BTreeSet<String>,
    /// Each package whose build script failed after it ran `$CARGO`, as for a nested build, which subrosa refuses
    /// (SR5011).
    refused: BTreeSet<String>,
}

/// The `sr build` of each member of `copy`, with the store `store`, the arguments `toolchain` of [`recording_toolchain`],
/// and `features`. A test request builds the test crates.
fn sr_command(
    (sr, toolchain): (&Path, &[String]),
    copy: &Path,
    store: &Path,
    (request, features): (Request, &[&str]),
) -> Command {
    let mut command = Command::new(sr);
    command
        .arg("--set")
        .arg(format!("store={}", store.display()))
        .args(toolchain)
        // Cargo builds each member (`--workspace`), and a plain `sr build` builds the default packages.
        .args(["build", "--workspace"])
        .args(features)
        .current_dir(copy);
    if request == Request::Test {
        command.args(["--kind", "test"]);
    }
    command
}

/// The plan of `sr` with the arguments `toolchain` of [`recording_toolchain`], with the crate of each compile in it.
fn plan(
    (sr, toolchain): (&Path, &[String]),
    copy: &Path,
    store: &Path,
    request: Request,
    features: &[&str],
) -> Result<Plan, String> {
    let output = run::output(
        sr_command((sr, toolchain), copy, store, (request, features)).args(["--plan", "--format", "json"]),
    )?;
    let mut units = Vec::new();
    let mut plan = Plan {
        crates: Vec::new(),
        members: BTreeSet::new(),
        hosts: BTreeMap::new(),
        cases: BTreeSet::new(),
        refused: BTreeSet::new(),
    };
    // Each planned compile once, with the path of the root for its symbol, as the shim records it in a build. A host
    // library and its twin on the target have one invocation ([`Plan::roles`]).
    let root = copy.display().to_string();
    let expand = |text: &str| match text.split_once("{external-root}") {
        Some((before, tail)) if let Some(path) = tail.strip_prefix(['/', '\\']) => {
            let path: PathBuf = Path::new(path).components().collect();
            format!("{before}{}", copy.join(path).display())
        }
        _ => text.replace(ROOT, &root),
    };
    let mut runs = Vec::new();
    for line in output.lines() {
        let record = Json::parse(line)?;
        match record.get("type").text() {
            "unit" => {
                if record.get("root").is_true() {
                    plan.members.insert(record.get("package").text().to_owned());
                }
                units.push(record.get("role").text() == "host");
            }
            "action" if !record.get("run").is_true() => {
                let unit = usize::try_from(record.get("unit").number()).unwrap_or(usize::MAX);
                let args: Vec<String> = (record.get("args").texts().iter()).map(|arg| expand(arg)).collect();
                let host = units.get(unit).copied().unwrap_or_default();
                let first = codegen(&args, "metadata").is_none_or(|metadata| {
                    let roles = plan.hosts.entry(metadata.to_owned()).or_default();
                    roles.insert(host) && roles.len() == 1
                });
                let env: BTreeMap<String, String> = (variables(&record).into_iter())
                    .map(|(name, value)| (name, expand(&value)))
                    .collect();
                if first && env.contains_key("CARGO_CRATE_NAME") {
                    runs.push((args, env));
                }
            }
            _ => {}
        }
    }
    let crates = crates(runs, &[copy, &copy.with_file_name("vendor")], |_| BTreeSet::new())?;
    plan.crates = plan.roles(crates);
    Ok(plan)
}

impl Plan {
    /// Each crate of `compiles` once for each unit whose compile has its `-C metadata`, in the role of that unit. A host
    /// library and its twin on the target have one invocation, so one compile stands for both, as two compiles of Cargo
    /// do. A compile of no unit of the plan is on the target.
    fn roles(&self, compiles: Vec<Crate>) -> Vec<Crate> {
        (compiles.into_iter())
            .flat_map(|krate| {
                let roles = krate.metadata.as_deref().and_then(|metadata| self.hosts.get(metadata));
                let roles = roles.cloned().unwrap_or_else(|| BTreeSet::from([false]));
                roles.into_iter().map(move |host| Crate { host, ..krate.clone() })
            })
            .collect()
    }
}

/// The workspace root symbol in a planned argument or variable.
const ROOT: &str = "{root}";

/// The value of the codegen option `name` (`-C name=value`) in the rustc arguments `args`.
fn codegen<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().find_map(|arg| arg.strip_prefix(name)?.strip_prefix('='))
}

/// The argument after the first `flag` in `args`.
fn after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let at = args.iter().position(|arg| arg == flag)?;
    args.get(at + 1).map(String::as_str)
}

/// Builds `copy` with [`recording_toolchain`]'s `toolchain` arguments, recording rustc runs in `records` and in the
/// output directory of each compile ([`record`]). A fresh store forces every action to run. Loads executed compiles
/// into `plan`. SR5011 warnings identify packages whose build scripts run `$CARGO` and continue. Errors identify
/// scripts that then fail. A compile stands for each unit of `plan` with its `-C metadata`, in the role of that
/// unit. Returns each crate that failed.
fn sr_build(
    (sr, toolchain): (&Path, &[String]),
    copy: &Path,
    (work, records): (&Path, &Path),
    (request, features): (Request, &[&str]),
    plan: &mut Plan,
) -> Result<Names, String> {
    let store = work.join("sr-store");
    fs::remove_dir_all(&store).unwrap_or_default();
    let mut command = sr_command((sr, toolchain), copy, &store, (request, features));
    let path = work.join(format!("sr-{}.log", request.name()));
    let log = fs::File::create(&path).map_err(named(&path))?;
    let errors = log.try_clone().map_err(named(&path))?;
    // A crate can fail with the features of subrosa, which the unit graph of Cargo explains (tokio-util needs `codec` in its
    // tests). The build keeps going, and each compile that ran is in the records, so the oracle prints the failure.
    eprintln!("── sr build {}", request.name());
    let status = command.stdout(log).stderr(errors).status();
    let text = fs::read_to_string(&path).unwrap_or_default();
    if !status.is_ok_and(|status| status.success()) {
        let failed = text.lines().rev().find(|line| line.contains("error[SR"));
        eprintln!("   {}", failed.unwrap_or("sr build failed with no coded error"));
    }
    // `error[SR5003]: build failed · 2 crates had errors (a, b)` and `the build script of `p` failed`.
    let mut failed: BTreeSet<String> = (text.lines())
        .filter_map(|line| line.split_once(" had errors (")?.1.strip_suffix(')'))
        .flat_map(|names| names.split(", ").map(normal_name))
        .collect();
    failed.extend(
        (text.lines())
            .filter_map(|line| line.split_once("the build script of `")?.1.split_once('`'))
            .map(|(package, _)| normal_name(package)),
    );
    // `warning: <package>@<version>: ran `cargo …`, which fails: sr answers only the queries of Cargo (SR5011)`
    let cases = (text.lines())
        .filter(|line| line.ends_with("(SR5011)"))
        .filter_map(|line| line.strip_prefix("warning: ")?.split_once('@'))
        .map(|(package, _)| package.to_owned())
        .collect();
    // `error[SR5011]: the build script of `p` runs a nested build of Cargo`
    let refused = (text.lines())
        .filter_map(|line| {
            line.strip_prefix("error[SR5011]: the build script of `")?
                .split_once("` runs a nested build of Cargo")
        })
        .map(|(package, _)| normal_name(package))
        .collect();
    let vendor = copy.with_file_name("vendor");
    // Each output directory of the store is in `out` (`Store::create_out`). The private directory of the operation holds
    // a copy of some of them until its end, which can come after the end of `sr`.
    let crates = compiles(
        &record_files(&[records, &store.join("out")])?,
        &[copy, &vendor],
        |env| {
            let planned =
                |name: &String| name.starts_with("CARGO") || name == "OUT_DIR" || TOOLS.contains(&name.as_str());
            env.keys().filter(|name| !planned(name)).cloned().collect()
        },
    )?;
    (plan.crates, plan.cases, plan.refused) = (plan.roles(crates), cases, refused);
    Ok(failed)
}

type Names = BTreeSet<String>;

/// The name of a crate or a package as both tools print it, with `-` for `_`.
fn normal_name(name: &str) -> String {
    name.trim().replace('_', "-")
}

/// A toolchain under `work` for the pinned channel, whose `rustc` is a copy of this binary that records each run into
/// `records` ([`shim`]). Its `lib`, `rustdoc`, and `cargo` are those of the real toolchain, so subrosa finds the same
/// sysroot. A toolchain that subrosa installs holds `cargo` too, which a build script finds first in `PATH`
/// (codspeed runs `cargo --version`). The arguments of subrosa that name it: the machine key `toolchains.<pin>`, and no
/// dist.
fn recording_toolchain(work: &Path, records: &Path) -> Result<Vec<String>, String> {
    let channel = run::pinned_toolchain()?.channel;
    let real = PathBuf::from(run::probe("rustc", &["--print", "sysroot"])?.trim());
    let sysroot = work.join("toolchain");
    fs::remove_dir_all(&sysroot).unwrap_or_default();
    let bin = sysroot.join("bin");
    fs::create_dir_all(&bin).map_err(named(&bin))?;
    let exe = |name: &str| format!("{name}{}", env::consts::EXE_SUFFIX);
    let shim = bin.join(exe("rustc"));
    fs::copy(env::current_exe().map_err(|error| error.to_string())?, &shim).map_err(named(&shim))?;
    let settings = format!(
        "{}\n{}\n",
        real.join("bin").join(exe("rustc")).display(),
        records.display()
    );
    write(shim.with_file_name(SHIM), settings)?;
    for tool in ["rustdoc", "cargo"] {
        let path = bin.join(exe(tool));
        link(&real.join("bin").join(exe(tool)), &path).map_err(named(&path))?;
    }
    let lib = sysroot.join("lib");
    link(&real.join("lib"), &lib).map_err(named(&lib))?;
    let key = format!("toolchains.{channel}={}", sysroot.display());
    Ok(["--set", &key, "--set", "dist="].map(str::to_owned).to_vec())
}

#[cfg(unix)]
fn link(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn link(target: &Path, link: &Path) -> std::io::Result<()> {
    match target.is_dir() {
        true => std::os::windows::fs::symlink_dir(target, link),
        false => std::os::windows::fs::symlink_file(target, link),
    }
}

/// Builds the Cargo copy with the recording wrapper, and reads each compile that Cargo ran. With `plan_only`, the
/// wrapper compiles nothing ([`PLAN_ONLY`]).
fn cargo_build(
    copy: &Path,
    work: &Path,
    host: &str,
    (request, plan_only): (Request, bool),
    features: &[&str],
) -> Result<(Vec<Crate>, BTreeSet<String>), String> {
    let records = work.join(format!("records-{}", request.name()));
    let target = work.join(format!("target-{}", request.name()));
    for dir in [&records, &target] {
        fs::remove_dir_all(dir).unwrap_or_default();
    }
    fs::create_dir_all(&records).map_err(named(&records))?;
    let wrapper = env::current_exe().map_err(|error| error.to_string())?;
    let mut args = vec![
        "build",
        "--offline",
        "--workspace",
        "--keep-going",
        "--target",
        host,
        "--quiet",
    ];
    if request == Request::Test {
        args.push("--tests");
    }
    args.extend(features);
    let mut cargo = cargo_in(copy, &args);
    if plan_only {
        cargo.env(PLAN_ONLY, "1");
    }
    let path = work.join(format!("cargo-{}.log", request.name()));
    cargo
        .env("RUSTC_WRAPPER", &wrapper)
        .env(RECORD, &records)
        .env("CARGO_TARGET_DIR", &target);
    // A crate can fail with Cargo too on this host. The build keeps going, and the oracle compares the crates that
    // fail.
    let log = fs::File::create(&path).map_err(named(&path))?;
    let errors = log.try_clone().map_err(named(&path))?;
    let built = step(&format!("cargo {}", args.join(" ")), cargo.stdout(log).stderr(errors));
    // A plan runs no crate code. A failed recorder leaves the plan incomplete.
    if plan_only && let Err(error) = &built {
        return Err(format!(
            "{error} while recording the Cargo plan (see {})",
            path.display()
        ));
    }
    let text = read(&path)?;
    // `could not compile `p` (bin "b")` names the crate `b` of the package `p`, and `(lib)` the crate `p`.
    let mut failed = BTreeSet::new();
    for line in text.lines() {
        if let Some((package, rest)) = line
            .split_once("could not compile `")
            .and_then(|(_, rest)| rest.split_once('`'))
        {
            let target = rest
                .split_once('"')
                .and_then(|(_, name)| name.split_once('"'))
                .map(|(name, _)| name);
            failed.insert(normal_name(target.unwrap_or(package)));
        } else if let Some((_, rest)) = line.split_once("failed to run custom build command for `") {
            failed.insert(normal_name(rest.split(' ').next().unwrap_or(rest)));
        }
    }
    if let Err(error) = built
        && failed.is_empty()
    {
        return Err(error);
    }
    let mut crates = compiles(
        &record_files(&[&records])?,
        &[copy, &copy.with_file_name("vendor")],
        |env| {
            let stdout = env
                .get("OUT_DIR")
                .map(|out| Path::new(out).with_file_name("run").join("stdout"));
            let stdout = stdout
                .and_then(|stdout| fs::read_to_string(stdout).ok())
                .unwrap_or_default();
            stdout
                .lines()
                .filter_map(|line| line.strip_prefix("cargo::").or_else(|| line.strip_prefix("cargo:")))
                .filter_map(|line| line.strip_prefix("rustc-env="))
                .map(|pair| pair.split('=').next().unwrap_or(pair).to_owned())
                .collect()
        },
    )?;
    // A plan holds no jobserver: subrosa gives `CARGO_MAKEFLAGS` to each process that it starts.
    if plan_only {
        for krate in &mut crates {
            krate.env.remove("CARGO_MAKEFLAGS");
        }
    }
    Ok((crates, failed))
}

/// The variables that subrosa gives each process for its tools, the home of the user, the jobserver, the tracer, and the
/// link of a Mac binary (`exec::link`): no build script discovered them.
const TOOLS: &[&str] = &[
    "PATH",
    "HOME",
    "LD_PRELOAD",
    "DYLD_INSERT_LIBRARIES",
    "SUBROSA_TRACE_DLL",
    "SUBROSA_TRACE",
    "SUBROSA_TRACE_SKIP",
    "SUBROSA_JOBSERVER",
    "SUBROSA_TRACE_SUPERVISOR",
    "SUBROSA_TRACE_SERVE",
    "SUBROSA_CARGO_REPORT",
    "SUBROSA_MAC_LINKER",
    "SUBROSA_MAC_OUT",
    "SUBROSA_MAC_RELATIVE_OUT",
    "SUBROSA_MAC_ARGUMENTS",
    "RUST_BUILD_FACTS",
    "SDKROOT",
    "TMPDIR",
    "MAKEFLAGS",
    "SystemRoot",
    "SystemDrive",
    "TEMP",
    "TMP",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "LOCALAPPDATA",
    "USERPROFILE",
];

/// The arguments and the variables of a rustc run.
type Run = (Vec<String>, BTreeMap<String, String>);

/// The variables of a record: each `[name, value]` pair of its `env`.
fn variables(record: &Json) -> BTreeMap<String, String> {
    (record.get("env").items().iter())
        .filter_map(|pair| match pair.items() {
            [name, value] => Some((name.text().to_owned(), value.text().to_owned())),
            _ => None,
        })
        .collect()
}

/// Each compile that a tool recorded into `records`, as [`crates`] reads it.
fn compiles(
    records: &[PathBuf],
    roots: &[&Path; 2],
    discovered: impl Fn(&BTreeMap<String, String>) -> BTreeSet<String>,
) -> Result<Vec<Crate>, String> {
    let mut runs = Vec::new();
    for path in records {
        let record = Json::parse(&read(path)?)?;
        runs.push((record.get("args").texts(), variables(&record)));
    }
    crates(runs, roots, discovered)
}

/// The crate of each compile of `runs`. A rustc run without `CARGO_CRATE_NAME`, of a build script or a probe, is no
/// compile. Compiles retain build variables and build-script variables named by `discovered`. Normalizes paths as
/// [`value`] does: `root`, `vendor`, their real paths, and the output of the run of each package as `<out:PACKAGE>`.
fn crates(
    runs: Vec<Run>,
    [root, vendor]: &[&Path; 2],
    discovered: impl Fn(&BTreeMap<String, String>) -> BTreeSet<String>,
) -> Result<Vec<Crate>, String> {
    let runs: Vec<Run> = runs
        .into_iter()
        .filter(|(_, env)| env.contains_key("CARGO_CRATE_NAME"))
        .collect();
    if let Some((_, env)) = runs
        .iter()
        .find(|(args, _)| !args.iter().any(|arg| arg == "--crate-name"))
    {
        let name = env.get("CARGO_CRATE_NAME").map_or("", String::as_str);
        return Err(format!("the compile of `{name}` names no crate in its arguments"));
    }
    let canonical = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let roots = [canonical(root), root.to_path_buf()];
    let mut paths: Vec<(String, String)> = [(canonical(vendor), "<vendor>"), (vendor.to_path_buf(), "<vendor>")]
        .into_iter()
        .chain(roots.iter().map(|root| (root.clone(), "<root>")))
        .map(|(path, symbol)| (path.display().to_string(), symbol.to_owned()))
        .collect();
    // A locked archive or Git member has the same package identity in Cargo's vendor directory and the store.
    let file = root.join("subrosa.lock");
    let mut locked = BTreeMap::new();
    match fs::read(&file) {
        Ok(bytes) => {
            let parsed = subrosa::format::lock::read(&bytes)
                .map_err(|error| format!("{}: {}", file.display(), error.message))?;
            let subrosa::format::lock::Read::One(lock) = parsed else {
                return Err(format!("{} has merge markers", file.display()));
            };
            for record in &lock.packages {
                if let Some((name, tree)) = subrosa::store::locked_source(record) {
                    let vendor = Path::new("<vendor>").join(format!("{name}-{}", record.version));
                    locked.insert(PathBuf::from(tree), vendor.display().to_string());
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", file.display())),
    }
    // The vendor name of the package at `dir`: a tree of the store, or its private copy in the output directory of the
    // run of its build script, `out/<directory>/source/<tree>` (`toolchain::lower::package_dir`).
    let vendored = |dir: &Path| {
        let below = |area: &str| {
            dir.ancestors()
                .find(|at| at.file_name().is_some_and(|name| name == area))
        };
        match (below("src-v1"), below("source")) {
            (Some(area), _) => locked.get(dir.strip_prefix(area.parent()?).ok()?),
            (None, Some(copy)) if copy.parent()?.parent()?.ends_with("out") => {
                locked.get(&Path::new("src-v1").join(dir.strip_prefix(copy).ok()?))
            }
            _ => None,
        }
    };
    // A compile names its package in `CARGO_MANIFEST_DIR`. The run of a build script can give a compile a path below
    // its own package, as the search path of `windows_x86_64_gnu`, which is a private copy under subrosa.
    let trees: BTreeMap<String, &String> = (runs.iter())
        .flat_map(|(args, env)| {
            let values = args
                .iter()
                .map(|arg| arg.rsplit_once('=').map_or(arg.as_str(), |(_, path)| path));
            env.get("CARGO_MANIFEST_DIR")
                .map(String::as_str)
                .into_iter()
                .chain(values)
        })
        .filter_map(|path| {
            (Path::new(path).ancestors()).find_map(|dir| Some((dir.to_str()?.to_owned(), vendored(dir)?)))
        })
        .collect();
    // Replace a Git member directory before the root package of the same repository.
    paths.splice(0..0, trees.into_iter().rev().map(|(dir, tree)| (dir, tree.clone())));
    // An output directory can lie in the root, so it goes first. Its package names it, so that a search path of a run
    // names the package whose build script printed it.
    let outs: BTreeMap<&String, &str> = (runs.iter())
        .filter_map(|(_, env)| {
            Some((
                env.get("OUT_DIR")?,
                env.get("CARGO_PKG_NAME").map_or("", String::as_str),
            ))
        })
        .collect();
    paths.splice(
        0..0,
        outs.into_iter()
            .map(|(out, package)| (out.clone(), format!("<out:{package}>"))),
    );
    let roots: Vec<(&str, &str)> = paths
        .iter()
        .map(|(path, symbol)| (path.as_str(), symbol.as_str()))
        .collect();
    let mut crates = Vec::new();
    for (args, mut env) in runs {
        let source = crate_source(&args).map(|source| {
            let file = root.join(source);
            env.get("CARGO_MANIFEST_DIR")
                .and_then(|dir| file.strip_prefix(dir).ok())
                .unwrap_or(source)
                .to_path_buf()
        });
        let discovered = discovered(&env);
        env.retain(|name, _| {
            // macOS sets the text encoding independently of build scripts. Compare its value on both sides.
            let set = matches!(name.as_str(), "CARGO" | "OUT_DIR")
                || name.starts_with("CARGO_")
                || (cfg!(target_os = "macos") && name == "__CF_USER_TEXT_ENCODING");
            (set && !matches!(name.as_str(), "CARGO_HOME" | "CARGO_TARGET_DIR")) || discovered.contains(name)
        });
        for (name, text) in &mut env {
            value(name, text, &roots);
        }
        let mut krate = Crate::of(&args, env);
        if let Some(source) = source {
            krate.source = source;
        }
        for link in &mut krate.links {
            replace_paths(link, &roots);
        }
        crates.push(krate);
    }
    Ok(crates)
}

/// The file name of each record ends so ([`record`]).
const RECORDED: &str = ".oracle.json";

/// Each record below `dirs`. A walk enters no link, so it reads each record once.
fn record_files(dirs: &[&Path]) -> Result<Vec<PathBuf>, String> {
    let (mut pending, mut found): (Vec<PathBuf>, _) = (dirs.iter().map(|dir| dir.to_path_buf()).collect(), Vec::new());
    while let Some(dir) = pending.pop() {
        // A build that compiles nothing makes no output directory.
        let entries = match fs::read_dir(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            entries => entries.map_err(named(&dir))?,
        };
        for entry in entries {
            let entry = entry.map_err(named(&dir))?;
            let kind = entry.file_type().map_err(named(entry.path()))?;
            match kind.is_dir() {
                true => pending.push(entry.path()),
                false if entry.file_name().to_string_lossy().ends_with(RECORDED) => found.push(entry.path()),
                false => {}
            }
        }
    }
    Ok(found)
}

/// A Cargo unit-graph entry. Holds features, input extern names, executed binaries, and whether it is an example test
/// (`test = true`).
#[derive(Default)]
struct Planned {
    features: BTreeSet<String>,
    externs: BTreeSet<String>,
    bins: BTreeSet<String>,
    example: bool,
    /// The `debuginfo` and `strip` of its profile.
    debug: DebugStrip,
    /// Its position in [`Graph::inputs`].
    index: usize,
}

/// A crate of a unit graph: its package, version, name, kind, and whether it is on the host.
type Key = (String, String, String, String, bool);

/// The `debuginfo` and `strip` of a profile, as rustc takes them. Cargo resolves `strip` from `debuginfo`.
type DebugStrip = (String, String);

/// The unit graph of Cargo for the members that the request builds.
#[derive(Default)]
struct Graph {
    /// Each unit, by crate.
    crates: BTreeMap<Key, Vec<Planned>>,
    /// Each package and feature of a unit that a proc-macro member reaches, with its test. Cargo resolves the features
    /// of these in the space of the target, and subrosa gives each role its own. So a package can take a
    /// feature of one role in the other, and one build script for both.
    unified: BTreeSet<(String, String)>,
    /// Features added by resolver 1 or an unused build dependency, verified by a second Cargo graph.
    resolution_features: BTreeSet<(String, String, String, bool)>,
    /// The count of each crate that a control graph builds another number of times ([`Graph::control`]).
    control_counts: BTreeMap<Key, usize>,
    /// The control graph for the target of the oracle ([`Graph::control`]).
    control: Option<Box<Graph>>,
    /// Each crate, `debuginfo`, and `strip` of a unit that Cargo plans when the request names no target, or no
    /// proc-macro member ([`Graph::macros`]). Cargo then gives a build unit that it shares with no target unit no
    /// debuginfo, and strips its debuginfo, as subrosa does. With the `--target` of the oracle, Cargo gives each build
    /// unit the debuginfo of its profile, and strips nothing.
    untargeted: BTreeSet<(Key, DebugStrip)>,
    /// The count of the units of each crate of a proc-macro member when the request leaves the member out, so that only
    /// the members that use it build it. Its units are in [`Graph::untargeted`] too.
    macros: BTreeMap<Key, usize>,
    /// Each proc macro that the request names. Cargo gives it the profile of the target, also when no other member uses
    /// it, so no request shows a unit of the host (wasmtime `component-macro-test-helpers`).
    macro_roots: BTreeSet<Key>,
    /// The crate of each unit, and the extern name and position of each of its inputs.
    keys: Vec<Key>,
    inputs: Vec<Vec<(String, usize)>>,
}

impl Graph {
    /// Takes what a control graph of Cargo explains: `control` for the target of the oracle and `untargeted` for no
    /// target, each resolved as subrosa resolves the features. Each feature that only this graph has comes from the
    /// resolution that the control leaves out. So does the count of each crate that the control builds another number
    /// of times. Cargo shares a unit of the host with one of the target when their features are equal, and a strip
    /// reads each unit that a unit reaches. So for each crate whose units differ from those of `original`, the graph
    /// with no target of this one, the `debuginfo` and `strip` of the control take the place of those of `original`.
    fn control(&mut self, (control, untargeted): (Graph, Graph), original: &Graph) {
        let units = |graph: &Graph, key: &Key| -> BTreeSet<(BTreeSet<String>, DebugStrip)> {
            (graph.crates.get(key).into_iter().flatten())
                .map(|unit| (unit.features.clone(), unit.debug.clone()))
                .collect()
        };
        let changed: BTreeSet<&Key> = (original.crates.keys().chain(untargeted.crates.keys()))
            .filter(|key| units(original, key) != units(&untargeted, key))
            .collect();
        self.untargeted.retain(|(key, _)| !changed.contains(key));
        for key in changed {
            self.untargeted.extend(
                units(&untargeted, key)
                    .into_iter()
                    .map(|(_, debug)| (key.clone(), debug)),
            );
        }
        self.resolution_features.extend(extra_features(self, &control));
        for (key, original) in &self.crates {
            let count = control.crates.get(key).map_or(0, Vec::len);
            if count != original.len() {
                self.control_counts.insert(key.clone(), count);
            }
        }
        self.control = Some(Box::new(control));
    }

    /// Whether a unit of the crate `key` reaches a unit of `package` through its inputs.
    fn reaches(&self, key: &Key, package: &str) -> bool {
        let mut queue: Vec<usize> = (self.crates.get(key).into_iter().flatten())
            .map(|unit| unit.index)
            .collect();
        // Each unit enters the queue once.
        let mut seen = BTreeSet::new();
        while let Some(unit) = queue.pop() {
            if seen.insert(unit) {
                queue.extend(self.inputs[unit].iter().map(|&(_, input)| input));
            }
        }
        seen.iter().any(|&unit| self.keys[unit].0 == package)
    }
}

/// Cargo resolves the build dependencies of a package even when it has no build script.
/// Read Cargo's target and dependency lists once for both requests.
fn inactive_build_scripts(copy: &Path) -> Result<Vec<PathBuf>, String> {
    let text = run::output(&mut cargo_in(copy, &["metadata", "--offline", "--format-version", "1"]))?;
    let document = Json::parse(&text)?;
    let mut manifests = Vec::new();
    for package in document.get("packages").items() {
        let builds = package
            .get("dependencies")
            .items()
            .iter()
            .any(|dep| dep.get("kind").text() == "build" && dep.get("target").is_null());
        let script = package.get("targets").items().iter().any(|target| {
            target
                .get("kind")
                .items()
                .iter()
                .any(|kind| kind.text() == "custom-build")
        });
        if builds && !script {
            let manifest = package.get("manifest_path").text();
            let file = fs::canonicalize(manifest).map_err(named(manifest))?;
            if !copy.parent().is_some_and(|root| file.starts_with(root)) {
                return Err(format!("manifest outside the Cargo fixture: {}", file.display()));
            }
            manifests.push(file);
        }
    }
    Ok(manifests)
}

/// Make each unconditional build edge inactive. The declaration still exists for features that name an optional edge.
/// TOML can open the same table in several headers. Each pass moves one original key.
fn without_build_tables(source: &str) -> Result<String, String> {
    use subrosa::format::toml;
    let mut text = source.to_owned();
    let doc = toml::parse(source.as_bytes()).map_err(|error| error.to_string())?;
    let targets = doc.table(doc.root(), "target").map_err(|error| error.to_string())?;
    let mut condition = "any()".to_owned();
    // Select an unused false condition, so an existing platform table keeps its original dependencies.
    for _ in 0..targets.map_or(0, |targets| doc.entries(targets).len()) {
        if !targets.is_some_and(|targets| doc.get(targets, &format!("cfg({condition})")).is_some()) {
            break;
        }
        condition = format!("all({condition})");
    }
    let key = format!("target.'cfg({condition})'.build-dependencies");
    for _ in 0..=source.len() {
        let doc = toml::parse(text.as_bytes()).map_err(|error| error.to_string())?;
        let next = doc
            .entries(doc.root())
            .find(|(key, _)| matches!(key.name.as_ref(), "build-dependencies" | "build_dependencies"));
        let Some((original, _)) = next else { return Ok(text) };
        text.replace_range(original.span.range(), &key);
    }
    Err("cannot move the build dependency tables".to_owned())
}

/// Compare against Cargo with the inactive build edges removed. Restore the private fixtures and their lock after the probe.
fn without_build_edges<T>(
    copy: &Path,
    manifests: &[PathBuf],
    run: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let lock = copy.join("Cargo.lock");
    let mut saved = vec![(lock.clone(), fs::read_to_string(&lock).map_err(|e| e.to_string())?)];
    let result = (|| {
        for file in manifests {
            let old = fs::read_to_string(file).map_err(|e| e.to_string())?;
            let edited = without_build_tables(&old)?;
            saved.push((file.clone(), old));
            fs::write(file, edited).map_err(|e| e.to_string())?;
        }
        run()
    })();
    let mut errors = Vec::new();
    for (file, text) in saved {
        if let Err(error) = fs::write(&file, text) {
            errors.push(format!("{}: {error}", file.display()));
        }
    }
    if errors.is_empty() {
        result
    } else {
        Err(errors.join("\n"))
    }
}

/// The original manifest and a resolver-2 control when Cargo selects resolver 1.
fn resolver_control(copy: &Path, default_one: bool) -> Result<Option<(String, String)>, String> {
    let original = fs::read_to_string(copy.join("Cargo.toml")).map_err(|e| e.to_string())?;
    let doc = subrosa::format::toml::parse(original.as_bytes()).map_err(|e| e.to_string())?;
    let mut owner = "package";
    let mut selected = default_one;
    for table in ["workspace", "package"] {
        if let Some(section) = doc.table(doc.root(), table).map_err(|e| e.to_string())? {
            if table == "workspace" {
                owner = table;
            }
            if let Some(resolver) = doc.string(section, "resolver").map_err(|e| e.to_string())? {
                selected = resolver == "1";
                owner = table;
                break;
            }
        }
    }
    if !selected {
        return Ok(None);
    }
    let edited = edit::set(&original, &[owner], "resolver", "\"2\"").map_err(|e| format!("{e:?}"))?;
    Ok(Some((original, edited)))
}

/// Each package, feature, and role of a unit of `first` that no unit of the same crate in `second` has.
fn extra_features(first: &Graph, second: &Graph) -> BTreeSet<(String, String, String, bool)> {
    let mut found = BTreeSet::new();
    for (key, units) in &first.crates {
        let other = second.crates.get(key).map_or(&[][..], Vec::as_slice);
        for feature in units.iter().flat_map(|unit| &unit.features) {
            if !other.iter().any(|unit| unit.features.contains(feature)) {
                found.insert((key.0.clone(), key.1.clone(), feature.clone(), key.4));
            }
        }
    }
    found
}

/// The unit graph of Cargo for `target`, or for a request that names no target. Then Cargo gives each unit the platform
/// of the host, and a unit is one of the host when a build script or a proc macro reaches it.
fn graph(
    copy: &Path,
    target: Option<&str>,
    request: Request,
    members: &BTreeSet<String>,
    flags: &[&str],
) -> Result<Graph, String> {
    // Cargo compiles no package for a request of no member, and fails.
    if members.is_empty() {
        return Ok(Graph::default());
    }
    // A registry package can share the name of a member, so the request names the members to leave out.
    let metadata = run::output(&mut cargo_in(
        copy,
        &["metadata", "--no-deps", "--offline", "--format-version", "1"],
    ))?;
    let packages = Json::parse(&metadata)?;
    let idle: Vec<&str> = (packages.get("packages").items().iter())
        .map(|package| package.get("name").text())
        .filter(|name| !members.contains(*name))
        .collect();
    let mut args = vec![
        "build",
        "--offline",
        "--workspace",
        "--unit-graph",
        "-Z",
        "unstable-options",
    ];
    if let Some(target) = target {
        args.extend(["--target", target]);
    }
    if request == Request::Test {
        args.push("--tests");
    }
    args.extend(flags);
    for member in &idle {
        args.extend(["--exclude", member]);
    }
    // The rustflags of the configuration can hold a cfg that a `[target]` table of a manifest reads.
    let output = run::output(&mut cargo_in(copy, &args))?;
    let document = Json::parse(&output)?;
    let units = document.get("units").items();
    let index = |value: &Json| {
        usize::try_from(value.number())
            .ok()
            .filter(|&index| index < units.len())
    };
    let mut graph = Graph::default();
    // The units that `starts` reach.
    let closure = |starts: Vec<usize>| {
        let (mut queue, mut seen) = (starts, BTreeSet::new());
        while let Some(unit) = queue.pop() {
            if seen.insert(unit) {
                queue
                    .extend((units[unit].get("dependencies").items().iter()).filter_map(|dep| index(dep.get("index"))));
            }
        }
        seen
    };
    let macro_kind =
        |unit: &Json| (unit.get("target").get("kind").items().iter()).any(|kind| kind.text() == "proc-macro");
    let roots: Vec<usize> = document.get("roots").items().iter().filter_map(index).collect();
    let macro_roots: Vec<usize> = roots.into_iter().filter(|&root| macro_kind(&units[root])).collect();
    for unit in closure(macro_roots.clone()) {
        let (package, _) = package_id(units[unit].get("pkg_id").text());
        for feature in units[unit].get("features").texts() {
            graph.unified.insert((package.clone(), feature));
        }
    }
    // With no target, each unit that a build script or a proc macro reaches is a unit of the host, the unit itself too.
    // A unit that the target shares with them is one of them: Cargo gives both roles its settings. The test of a proc
    // macro is a unit of the host too, with the features of the host (`UnitFor::new_host_test` of Cargo).
    let hosted = match target {
        Some(_) => (0..units.len())
            .filter(|&unit| units[unit].get("platform").is_null())
            .collect(),
        None => closure(
            (0..units.len())
                .filter(|&unit| {
                    let kinds = units[unit].get("target").get("kind").texts();
                    (kinds.iter()).any(|kind| kind == "custom-build" || kind == "proc-macro")
                })
                .collect(),
        ),
    };
    let key = |position: usize| {
        let unit = &units[position];
        let target = unit.get("target");
        let kind = if unit.get("mode").text() == "test" {
            "test".to_owned()
        } else {
            let types: Vec<&str> = (target.get("crate_types").items().iter())
                .map(|kind| crate_type(kind.text()))
                .collect();
            types.join(",")
        };
        let (package, version) = package_id(unit.get("pkg_id").text());
        let name = target.get("name").text().replace('-', "_");
        (package, version, name, kind, hosted.contains(&position))
    };
    graph.keys = (0..units.len()).map(key).collect();
    graph.macro_roots = macro_roots.iter().map(|&root| key(root)).collect();
    graph.inputs = (units.iter())
        .map(|unit| {
            (unit.get("dependencies").items().iter())
                .filter_map(|dep| Some((dep.get("extern_crate_name").text().to_owned(), index(dep.get("index"))?)))
                .collect()
        })
        .collect();
    for (position, unit) in units.iter().enumerate() {
        if unit.get("mode").text() == "run-custom-build" {
            continue;
        }
        let target = unit.get("target");
        let key = key(position);
        let kind = key.3.clone();
        // A level is a number, and a part of the lines is a name (`line-tables-only`).
        let debuginfo = unit.get("profile").get("debuginfo");
        // `{"resolved": {"Named": "debuginfo"}}` or `{"deferred": "None"}`.
        let strip = unit.get("profile").get("strip");
        let strip = [strip.get("resolved"), strip.get("deferred")]
            .into_iter()
            .map(|value| match value.get("Named").text() {
                "" => value.text(),
                name => name,
            })
            .find(|name| !name.is_empty())
            .unwrap_or("none")
            .to_lowercase();
        let mut planned = Planned {
            features: unit.get("features").texts().into_iter().collect(),
            example: kind == "test" && (target.get("kind").items().iter()).any(|kind| kind.text() == "example"),
            debug: (
                match debuginfo.text() {
                    "" => debuginfo.number().to_string(),
                    name => name.to_owned(),
                },
                strip,
            ),
            index: position,
            ..Planned::default()
        };
        for dep in unit.get("dependencies").items() {
            let Some(input) = usize::try_from(dep.get("index").number())
                .ok()
                .and_then(|index| units.get(index))
            else {
                continue;
            };
            if input
                .get("target")
                .get("kind")
                .items()
                .iter()
                .any(|kind| kind.text() == "bin")
            {
                planned.bins.insert(input.get("target").get("name").text().to_owned());
            }
            planned.externs.insert(dep.get("extern_crate_name").text().to_owned());
        }
        graph.crates.entry(key).or_default().push(planned);
    }
    Ok(graph)
}

/// Cargo package-ID name and version. Reads fragment `name@version`, otherwise the final URL component and fragment.
fn package_id(id: &str) -> (String, String) {
    let (url, fragment) = id.split_once('#').unwrap_or((id, ""));
    match fragment.split_once('@') {
        Some((name, version)) => (name.to_owned(), version.to_owned()),
        None => {
            let name = url.trim_end_matches('/').rsplit('/').next().unwrap_or(url);
            (name.to_owned(), fragment.to_owned())
        }
    }
}

/// A crate type as subrosa names it. An `rlib` is the `lib` of rustc. Cargo passes the `rlib` of a manifest, which
/// `sr import` reads as `lib`.
fn crate_type(kind: &str) -> &str {
    if kind == "rlib" { "lib" } else { kind }
}

/// Compares the crates of Cargo and of subrosa, prints each difference that nothing explains, and returns their count.
/// Returns the count of the differences that nothing explains, and each crate whose features differ, by its name.
fn compare(
    cargo: &[Crate],
    (plan, request, check_lto): (&Plan, Request, bool),
    (graph, library_profiles): (&Graph, &BTreeSet<(Key, DebugStrip)>),
    report: &str,
    used: &mut [bool],
) -> (usize, BTreeSet<String>) {
    // A library of several crate types compares as one crate for each type that subrosa compiles (KNOWN): each type of
    // a member in a build, and its library alone in a test run and in a dependency. Each such crate keeps the unit of
    // Cargo of the library (`units`), so a type that subrosa does not compile is a difference that nothing explains.
    let known = (KNOWN.iter()).position(|known| known.host && known.field == "crate-type");
    let mut units: BTreeMap<(String, String, String, String, bool), String> = BTreeMap::new();
    let mut split_crates = Vec::new();
    // The crate of each library that Cargo compiles with another crate type. Cargo links its whole library into a
    // dependent library, and subrosa links its metadata alone.
    let mut whole = BTreeMap::new();
    for krate in cargo {
        let kinds: Vec<&str> = krate.kind.split(',').collect();
        let (own, library): (Vec<&str>, Vec<&str>) =
            (kinds.iter()).partition(|&&kind| matches!(kind, "cdylib" | "staticlib"));
        let split = match request {
            Request::Build => !own.is_empty() && kinds.len() > 1,
            Request::Test => !own.is_empty() && !library.is_empty(),
        };
        if !split {
            split_crates.push(Cow::Borrowed(krate));
            continue;
        }
        if let Some(index) = known {
            used[index] = true;
        }
        whole.insert(krate.name.clone(), own[0].to_owned());
        let mut crates: Vec<Crate> = match request {
            Request::Build if krate.member() => (own.iter())
                .map(|&kind| Crate {
                    kind: kind.to_owned(),
                    ..krate.clone()
                })
                .collect(),
            _ => Vec::new(),
        };
        if !library.is_empty() {
            // Such a run links whole libraries, and a library alone takes their metadata.
            let externs = (krate.externs.iter())
                .map(|(name, file)| (name.clone(), file.replace(".rlib", ".rmeta")))
                .collect();
            crates.push(Crate {
                kind: library.join(","),
                externs,
                ..krate.clone()
            });
        }
        for part in crates {
            let (package, version, _, name, kind, host) = part.key();
            units.insert((package, version, name, kind, host), krate.kind.clone());
            split_crates.push(Cow::Owned(part));
        }
    }
    let cargo = split_crates;
    // The key of the unit of Cargo of a crate: its own key, or the key of the library that a split took it from.
    let unit_of = |key: (String, String, String, String, bool)| match units.get(&key) {
        Some(kind) => (key.0, key.1, key.2, kind.clone(), key.4),
        None => key,
    };
    // Each crate of Cargo that a refused build script keeps from subrosa: a crate of its package, or one that links it.
    let refused: BTreeSet<&str> = (cargo.iter())
        .filter(|krate| plan.refused.contains(&normal_name(&krate.package)))
        .map(|krate| krate.name.as_str())
        .collect();
    let mut keys: BTreeMap<_, (Vec<&Crate>, Vec<&Crate>)> = BTreeMap::new();
    for krate in &cargo {
        keys.entry(krate.key()).or_default().0.push(krate);
    }
    for krate in &plan.crates {
        keys.entry(krate.key()).or_default().1.push(krate);
    }
    // A member whose import report names a dependency on itself (nix): native leaves out that edge. Cargo builds each
    // unit that only such an edge reaches.
    let changed =
        |krate: &Crate| (krate.manifest()).is_some_and(|manifest| edges_changed(report, &manifest, &krate.package));
    // Crates widened by Cargo inherit edges of extra features. Explains differences when every missing subrosa feature
    // comes from proc-macro-member or resolver-1 unification.
    let mut widened = BTreeSet::new();
    let (mut dropped, mut reached) = (BTreeSet::new(), BTreeSet::new());
    for ((package, version, _, name, kind, host), (in_cargo, in_sr)) in &keys {
        let Some(krate) = in_sr.first() else {
            continue;
        };
        let features = |crates: &[&Crate]| -> BTreeSet<String> {
            crates.iter().flat_map(|krate| krate.features.iter().cloned()).collect()
        };
        let gap: Vec<String> = features(in_cargo).difference(&features(in_sr)).cloned().collect();
        let wide = !gap.is_empty()
            && gap.iter().all(|feature| {
                graph.unified.contains(&(package.clone(), feature.clone()))
                    || graph
                        .resolution_features
                        .contains(&(package.clone(), version.clone(), feature.clone(), *host))
            });
        let linked: BTreeSet<&str> = in_sr
            .iter()
            .flat_map(|krate| &krate.externs)
            .map(|(name, _)| name.as_str())
            .collect();
        let key = unit_of((package.clone(), version.clone(), name.clone(), kind.clone(), *host));
        let planned = graph.crates.get(&key).map_or(&[][..], Vec::as_slice);
        let mut queue: Vec<usize> = (planned.iter().flat_map(|unit| &graph.inputs[unit.index]))
            .filter(|(name, _)| !linked.contains(name.as_str()) && (wide || changed(krate)))
            .map(|&(_, input)| input)
            .collect();
        while let Some(unit) = queue.pop() {
            if dropped.insert(unit) {
                queue.extend(graph.inputs[unit].iter().map(|&(_, input)| input));
            }
        }
        if wide {
            // A widened crate also asks its inputs for features (`time-macros?/serde` of time).
            let mut queue: Vec<usize> = (planned.iter().flat_map(|unit| &graph.inputs[unit.index]))
                .map(|&(_, input)| input)
                .collect();
            while let Some(unit) = queue.pop() {
                if reached.insert(unit) {
                    queue.extend(graph.inputs[unit].iter().map(|&(_, input)| input));
                }
            }
            widened.insert(key);
        }
    }
    let reached: BTreeSet<_> = reached.into_iter().map(|unit| &graph.keys[unit]).collect();
    let dropped: BTreeSet<_> = dropped.into_iter().map(|unit| &graph.keys[unit]).collect();
    let (mut unexplained, mut varied) = (0, BTreeSet::new());
    // What explained each difference: KNOWN, the unit graph of Cargo, the import report, and a compatibility case of subrosa.
    let mut by = [0; 4];
    // Compare a rejected Cargo declaration at the same granularity as rustc, for the member that reported it.
    let mut rejected: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for line in report.lines().filter_map(|line| line.strip_prefix("warning[SR3002]: ")) {
        if let Some((manifest, cfg)) = line
            .strip_suffix("` is not imported as written")
            .and_then(|line| line.split_once(": `check-cfg = "))
        {
            rejected.entry(manifest).or_default().extend(check_cfgs(cfg));
        }
    }
    let compared = keys.len();
    for ((package, version, _, name, kind, host), (mut in_cargo, mut in_sr)) in keys {
        let label = format!("{package}/{name} {kind} {}", if host { "host" } else { "target" });
        let test = kind == "test";
        let this = unit_of((package.clone(), version.clone(), name.clone(), kind, host));
        let wide = widened.contains(&this);
        let planned = graph.crates.get(&this);
        let contexts = |known: usize| planned.map_or(0, Vec::len) == known;
        // Whether the features of the pair differ. Its build script then ran with other features, and a part that it
        // discovered can differ. So can each part of a package whose build script ran `$CARGO` (SR5011), which fails.
        let features = Cell::new(false);
        // Whether subrosa gives the pair the `debuginfo` and `strip` that Cargo gives the crate when the request names no
        // target.
        let untargeted = Cell::new(false);
        let case = plan.cases.contains(&package);
        // Explains one difference, or prints it. `derived` holds for a part that a build script can discover.
        let mut explain = |field: &str, item: &str, side: Side, manifest: Option<&str>, derived: bool| {
            let (by_features, by_case) = (derived && features.get(), derived && case);
            let known =
                (KNOWN.iter()).position(|known| known.host && known.field == field && known.items.contains(&item));
            let by_workspace = side == Side::Cargo
                && planned.is_none_or(|planned| {
                    planned.iter().all(|unit| match field {
                        "feature" => !unit.features.contains(item),
                        "extern" => !unit.externs.contains(item),
                        "env" => item
                            .strip_prefix("CARGO_BIN_EXE_")
                            .is_some_and(|bin| !unit.bins.contains(bin)),
                        _ => false,
                    })
                });
            // Cargo gives a feature of a package that a proc-macro member reaches to each role, and builds one build
            // script for both.
            let by_unified = match (field, side) {
                ("feature", Side::Cargo) => {
                    let resolver_1 = (package.clone(), version.clone(), item.to_owned(), host);
                    graph.resolution_features.contains(&resolver_1)
                        || (graph.unified.contains(&(package.clone(), item.to_owned()))
                            && (reached.contains(&this)
                                || (plan.crates.iter())
                                    .any(|krate| krate.package == package && krate.features.contains(item))))
                }
                ("contexts", Side::Sr) => {
                    item == "build_script_build" && graph.unified.iter().any(|(unified, _)| *unified == package)
                }
                ("profile", _) => {
                    (item.starts_with("debuginfo=") || item.starts_with("strip="))
                        && (untargeted.get()
                            || (graph.macro_roots.contains(&this) && !graph.macros.contains_key(&this)))
                }
                _ => false,
            };
            // Test-dependency features enabled by dependent features or by self-dependencies in package tests (nix).
            // Native omits these.
            let by_test = field == "feature" && side == Side::Cargo && {
                let facts = [
                    format!("`{package}/{item}` in feature"),
                    format!("the dependency of `{package}` on itself"),
                ];
                report.lines().any(|line| facts.iter().any(|fact| line.contains(fact)))
            };
            let by_edges = field == "extern"
                && (manifest.is_some_and(|manifest| edges_changed(report, manifest, &package))
                    || (side == Side::Cargo && wide));
            // The legacy `--cfg <name>` of `[target.<platform>] rustflags` reaches each unit of the platform, also one
            // of the host, as under Cargo with no `--target`, and its check-cfg declares the cfg (zed `tokio_unstable`).
            let flagged = |name: &str| report.contains(&format!("`--cfg {name}` of `target."));
            let by_flags = side == Side::Sr
                && match field {
                    "cfg" => host && flagged(item),
                    "check-cfg" => {
                        (item.strip_prefix("cfg(").and_then(|cfg| cfg.strip_suffix(')'))).is_some_and(flagged)
                    }
                    _ => false,
                };
            let by_import = by_test
                || by_edges
                || by_flags
                || manifest.is_some_and(|manifest| match (field, side) {
                    ("check-cfg", Side::Cargo) => rejected.get(manifest).is_some_and(|cfgs| cfgs.contains(item)),
                    _ => imported(report, manifest, field, item),
                });
            // On a Linux host, subrosa builds each host unit of rustix with `--cfg rustix_use_libc`, so that the tracer
            // sees the calls of a build script or a proc macro (`src/plan/units.rs`). The host rustix then takes libc
            // and errno in place of linux-raw-sys, and its build script prints other cfgs.
            let by_tracer = cfg!(target_os = "linux")
                && host
                && match (package.as_str(), field, side) {
                    ("rustix", "cfg", _) => true,
                    ("rustix", "extern", Side::Sr) => matches!(item, "libc" | "libc_errno"),
                    ("rustix" | "libc", "contexts", Side::Sr) => item == "build_script_build",
                    ("errno", "contexts", Side::Sr) => item == "errno",
                    ("libc", "feature", Side::Sr) => item == "extra_traits",
                    ("linux-raw-sys", "feature", Side::Cargo) => matches!(item, "auxvec" | "elf" | "errno"),
                    _ => false,
                };
            match known {
                Some(index) => {
                    used[index] = true;
                    by[0] += 1;
                }
                None if by_tracer => by[0] += 1,
                None if by_workspace || by_unified || by_features => by[1] += 1,
                None if by_import => by[2] += 1,
                None if by_case => by[3] += 1,
                None => {
                    unexplained += 1;
                    eprintln!("   {label}: {field} `{item}` {}", side.name());
                }
            }
        };
        if in_cargo.len() != in_sr.len() {
            let side = if in_cargo.len() > in_sr.len() {
                Side::Cargo
            } else {
                Side::Sr
            };
            // Cargo builds a crate more often when its unit graph for the members of the request does too. Native has
            // no test of an example, and no `test = false` of a library or a binary: the report names
            // `example.test`, `lib.test`, or `bin.test`.
            let manifest = (in_cargo.first().or_else(|| in_sr.first())).and_then(|krate| krate.manifest());
            let reported =
                |fact: &str| (manifest.as_deref()).is_some_and(|manifest| imported(report, manifest, "contexts", fact));
            let crate_key = |host| (this.0.clone(), this.1.clone(), this.2.clone(), this.3.clone(), host);
            let by_report = match side {
                Side::Cargo => {
                    (planned.is_some_and(|planned| planned.iter().any(|unit| unit.example)) && reported("example.test"))
                        || dropped.contains(&crate_key(host))
                }
                // subrosa compiles each case of a `ui` crate as a unit of the plan, as trybuild names it, where the import
                // converts a trybuild test. Cargo builds the case when the test runs (polars `pyo3-polars-derive`).
                _ => {
                    (test && (reported("lib.test") || reported("bin.test")))
                        || (name == "trybuild000" && report.contains("of kind `ui` replaces the test"))
                }
            };
            if graph.control_counts.get(&this) == Some(&in_sr.len())
                || (side == Side::Cargo && (contexts(in_sr.len()) || graph.macros.get(&this) == Some(&in_sr.len())))
            {
                by[1] += 1;
            } else if by_report {
                by[2] += 1;
            } else if side == Side::Cargo
                && in_sr.is_empty()
                && !refused.is_empty()
                && !linked(&name, &cargo).is_disjoint(&refused)
            {
                by[3] += 1;
            } else {
                explain("contexts", &name, side, None, false);
            }
            continue;
        }
        // Pair equal targets first. The source distinguishes same-named library, binary, and integration test harnesses.
        in_cargo.sort_by(|a, b| a.compare_target(b));
        in_sr.sort_by(|a, b| a.compare_target(b));
        let mut pairs = Vec::new();
        in_cargo.retain(|a| {
            let equal = in_sr.iter().position(|b| a.compare_target(b).is_eq());
            equal.map(|index| pairs.push((*a, in_sr.remove(index)))).is_none()
        });
        pairs.extend(in_cargo.into_iter().zip(in_sr));
        for (a, b) in pairs {
            if check_lto {
                eprintln!("   {label} LTO: Cargo {:?}, sr {:?}", a.lto, b.lto);
                if a.lto != b.lto {
                    explain("lto", &format!("{:?}", b.lto), Side::Sr, None, false);
                }
            } else if a
                .profile
                .iter()
                .any(|flag| flag.starts_with("opt-level=") && flag != "opt-level=0")
                && a.lto.iter().any(|flag| flag == "lto=off") != b.lto.iter().any(|flag| flag == "lto=off")
            {
                explain("lto", &format!("{:?}", b.lto), Side::Sr, None, false);
            }
            let manifest = b.manifest();
            let member = manifest.as_deref();
            features.set(a.features != b.features);
            let of = |name: &str| (b.profile.iter()).find_map(|item| item.strip_prefix(name));
            untargeted.set(of("debuginfo=").zip(of("strip=")).is_some_and(|(level, strip)| {
                let profile = (this.clone(), (level.to_owned(), strip.to_owned()));
                // Native omits Cargo's separate strip process for Apple host tools with no debug information.
                let matches = |profiles: &BTreeSet<(Key, DebugStrip)>| {
                    profiles.contains(&profile)
                        || cfg!(target_vendor = "apple")
                            && host
                            && level == "0"
                            && strip == "none"
                            && profiles.contains(&(this.clone(), ("0".to_owned(), "debuginfo".to_owned())))
                };
                if matches(&graph.untargeted) {
                    return true;
                }
                let mut target = this.clone();
                target.4 = false;
                // Cargo can give a host library the target profile when both roles build it.
                // A native host with a different action keeps its host profile. Cargo's macro-only request verifies it.
                let separate = b
                    .metadata
                    .as_ref()
                    .and_then(|id| plan.hosts.get(id))
                    .is_some_and(|roles| !roles.contains(&false));
                host && separate && graph.crates.contains_key(&target) && matches(library_profiles)
            }));
            if features.get() {
                varied.insert(b.name.clone());
            }
            if a.edition != b.edition {
                explain("edition", &b.edition, Side::Sr, member, false);
            }
            for (field, a, b) in [
                ("feature", &a.features, &b.features),
                ("cfg", &a.cfgs, &b.cfgs),
                ("check-cfg", &a.checks, &b.checks),
                ("profile", &a.profile, &b.profile),
            ] {
                let derived = !matches!(field, "feature" | "profile");
                a.difference(b)
                    .for_each(|item| explain(field, item, Side::Cargo, member, derived));
                b.difference(a)
                    .for_each(|item| explain(field, item, Side::Sr, member, derived));
            }
            let externs = |krate: &Crate| -> BTreeSet<String> {
                krate
                    .externs
                    .iter()
                    .map(|(name, file)| format!("{name}={file}"))
                    .collect()
            };
            // A search path of the run of a package that the control graph does not reach from the crate: Cargo
            // reaches that package only through the resolution that subrosa leaves out (reqwest-middleware 0.5.2, whose
            // dev-dependency gives reqwest its TLS under resolver 1).
            let unreached = |link: &String| {
                (link.strip_prefix("-L native=<out:"))
                    .and_then(|rest| rest.split_once('>'))
                    .is_some_and(|(package, _)| {
                        graph
                            .control
                            .as_ref()
                            .is_some_and(|control| !control.reaches(&this, package))
                    })
            };
            let cargo: Vec<&String> = (a.links.iter())
                .filter(|link| b.links.contains(link) || !unreached(link))
                .collect();
            if cargo != b.links.iter().collect::<Vec<_>>() {
                let item = format!("{}` against `{}", b.links.join(" "), a.links.join(" "));
                explain("links", &item, Side::Both, member, true);
            }
            if a.linker != b.linker {
                for (linker, side) in [(&a.linker, Side::Cargo), (&b.linker, Side::Sr)] {
                    if let Some(linker) = linker {
                        explain("linker", linker, side, member, false);
                    }
                }
            }
            let eb = externs(b);
            let mut ea = externs(a);
            for item in ea.clone() {
                let Some((stem, own)) = (item.strip_suffix(".rlib"))
                    .and_then(|stem| Some((stem, whole.get(stem.split_once('=')?.1)?)))
                    .filter(|(stem, _)| eb.contains(&format!("{stem}.rmeta")))
                else {
                    continue;
                };
                ea.remove(&item);
                ea.insert(format!("{stem}.rmeta"));
                explain("crate-type", own, Side::Cargo, member, false);
            }
            for item in ea.difference(&eb) {
                explain(
                    "extern",
                    item.split('=').next().unwrap_or(item),
                    Side::Cargo,
                    member,
                    false,
                );
            }
            for item in eb.difference(&ea) {
                explain(
                    "extern",
                    item.split('=').next().unwrap_or(item),
                    Side::Sr,
                    member,
                    false,
                );
            }
            for name in a.env.keys().chain(b.env.keys()).collect::<BTreeSet<_>>() {
                // A variable that a build script discovered: each name but those of Cargo.
                let derived = !name.starts_with("CARGO") && name != "OUT_DIR";
                match (a.env.get(name), b.env.get(name)) {
                    (Some(x), Some(y)) if x == y => {}
                    (Some(_), Some(y))
                        if name == "CARGO_MANIFEST_PATH"
                            && Path::new(y).file_name() == Some("subrosa.toml".as_ref()) =>
                    {
                        explain("manifest", "subrosa.toml", Side::Sr, member, false);
                    }
                    (_, None) => explain("env", name, Side::Cargo, member, derived),
                    (None, _) => explain("env", name, Side::Sr, member, derived),
                    _ => explain("env", name, Side::Both, member, derived),
                }
            }
        }
    }
    eprintln!(
        "   {compared} crates; explained by KNOWN {}, the unit graph of Cargo {}, the import report {}, a compatibility \
         case {}",
        by[0], by[1], by[2], by[3]
    );
    (unexplained, varied)
}

/// Whether import reports the target key, platform cfg, feature, or package field for this member.
fn imported(report: &str, manifest: &str, field: &str, item: &str) -> bool {
    let fact = match field {
        // Native declares the custom cfg that a platform reads.
        "check-cfg" => {
            let name = (item.strip_prefix("cfg(")).and_then(|rest| rest.split([',', ')']).next());
            format!("`{}` in `[cfg]`", name.unwrap_or(item))
        }
        "feature" => format!("`{item}/…` in feature"),
        "contexts" => format!("`{item}`"),
        // A member without a package field takes the field of the workspace in native (rust-analyzer).
        "env" => match item.strip_prefix("CARGO_PKG_") {
            Some(key) => format!("the missing `{}` of", key.to_lowercase().replace('_', "-")),
            None => return false,
        },
        _ => return false,
    };
    let file = format!("]: {manifest}: ");
    report.lines().any(|line| line.contains(&file) && line.contains(&fact))
}

/// Whether import reports changed edges for `package` with Cargo `manifest`. Native omits self-dependencies whose
/// features reach each edge (nix).
fn edges_changed(report: &str, manifest: &str, package: &str) -> bool {
    let (file, own) = (
        format!("]: {manifest}: "),
        format!("the dependency of `{package}` on itself"),
    );
    (report.lines()).any(|line| line.contains(&file) && line.contains(&own))
}

/// The side of a difference: the item of one tool, or a value that each has.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Cargo,
    Sr,
    Both,
}

impl Side {
    const fn name(self) -> &'static str {
        match self {
            Self::Cargo => "only in Cargo",
            Self::Sr => "only in subrosa",
            Self::Both => "differs",
        }
    }
}

/// The recording wrapper of Cargo: records this rustc run into `dir`, then runs rustc.
pub(crate) fn record_run(dir: &Path, args: &[std::ffi::OsString]) -> ExitCode {
    let Some((rustc, args)) = args.split_first() else {
        // Cargo runs the build script of a plan-only build ([`stub`]) with no argument. It prints nothing.
        return match env::var_os(PLAN_ONLY) {
            Some(_) => ExitCode::SUCCESS,
            None => ExitCode::FAILURE,
        };
    };
    record(dir, Path::new(rustc), args, false)
}

/// The file beside [`shim`] that names the real rustc and the directory of the records, one on each line.
const SHIM: &str = "oracle.txt";

/// The recording `rustc` of the toolchain that subrosa builds with ([`recording_toolchain`]): a copy of this binary at
/// `exe`. subrosa gives rustc no variable of its own, so it reads its settings from [`SHIM`] beside it.
pub(crate) fn shim(exe: &Path, args: &[std::ffi::OsString]) -> ExitCode {
    let settings = fs::read_to_string(exe.with_file_name(SHIM)).unwrap_or_default();
    let (Some(rustc), Some(records)) = (settings.lines().next(), settings.lines().nth(1)) else {
        eprintln!(
            "oracle: {} names no rustc and no records",
            exe.with_file_name(SHIM).display()
        );
        return ExitCode::FAILURE;
    };
    record(Path::new(records), Path::new(rustc), args, true)
}

/// Writes the arguments of this rustc run and its environment into a new file of `dir`, then runs `rustc` with
/// `args`. Argument files hold one argument per line. subrosa uses them for every Windows compile. Cargo uses them when
/// Windows rejects long command lines. Each tool removes its file after the run. A compile of a plan-only build runs no
/// rustc ([`stub`]).
///
/// With `out`, the file of a compile of an action, whose crate is in `CARGO_CRATE_NAME`, goes into its output
/// directory. The write rule of subrosa refuses a compile that loads a proc macro each other directory that stays after
/// the build (`Exec::writes`). The result of the compile names as its artifacts only the files that rustc reported,
/// and the trace of no action holds a path of the store. A rustc run of a build script keeps its file out of
/// `OUT_DIR`, whose whole tree is the output of the run. The oracle reads the records of subrosa in the output
/// directories of its store ([`record_files`]).
fn record(dir: &Path, rustc: &Path, args: &[std::ffi::OsString], out: bool) -> ExitCode {
    // Probes from build scripts have no crate. They must not write a record outside their output directory.
    if env::var_os("CARGO_CRATE_NAME").is_none() {
        return run_rustc(rustc, args);
    }
    let mut recorded = Vec::new();
    for arg in args {
        let Some(arg) = arg.to_str() else {
            eprintln!("oracle: the compiler record requires a Unicode argument: {arg:?}");
            return ExitCode::FAILURE;
        };
        match arg.strip_prefix('@').map(fs::read_to_string) {
            Some(Ok(text)) => recorded.extend(text.lines().map(str::to_owned)),
            _ => recorded.push(arg.to_owned()),
        }
    }
    let dir = match after(&recorded, "--out-dir").filter(|_| out) {
        Some(output) => Path::new(output),
        None => dir,
    };
    let mut w = Writer::new();
    w.object_start();
    w.key("cwd");
    w.string(&env::current_dir().unwrap_or_default().to_string_lossy());
    w.key("args");
    w.array_start();
    for arg in &recorded {
        w.string(arg);
    }
    w.array_end();
    w.key("env");
    w.array_start();
    for (name, value) in env::vars_os() {
        w.array_start();
        w.string(&name.to_string_lossy());
        w.string(&value.to_string_lossy());
        w.array_end();
    }
    w.array_end();
    w.object_end();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let file = dir.join(format!("{}-{nanos}{RECORDED}", std::process::id()));
    if let Err(error) = fs::write(&file, w.finish()) {
        eprintln!("oracle: {}: {error}", file.display());
        return ExitCode::FAILURE;
    }
    if env::var_os(PLAN_ONLY).is_some() {
        return stub(&recorded);
    }
    run_rustc(rustc, args)
}

fn run_rustc(rustc: &Path, args: &[std::ffi::OsString]) -> ExitCode {
    match Command::new(rustc).args(args).status() {
        Ok(status) => ExitCode::from(u8::try_from(status.code().unwrap_or(1)).unwrap_or(1)),
        Err(error) => {
            eprintln!("oracle: {}: {error}", rustc.display());
            ExitCode::FAILURE
        }
    }
}

/// Answers the compile `args` of a plan-only build of Cargo with no output of rustc. Cargo starts each later unit all
/// the same, because it reads no output of a library that it does not link. A build script gets a link to this binary,
/// which prints nothing when Cargo runs it ([`record_run`]).
fn stub(args: &[String]) -> ExitCode {
    // Cargo names the crate of the build script `build.rs` `build_script_build`, and that of `builder/main.rs`
    // `build_script_main`.
    let script = after(args, "--crate-name").filter(|name| name.starts_with("build_script_"));
    let (Some(name), Some("bin")) = (script, after(args, "--crate-type")) else {
        return ExitCode::SUCCESS;
    };
    let extra = codegen(args, "extra-filename").unwrap_or_default();
    let Some(out) = after(args, "--out-dir") else {
        eprintln!("oracle: the compile of `{name}` names no `--out-dir`");
        return ExitCode::FAILURE;
    };
    let file = Path::new(out).join(format!("{name}{extra}{}", env::consts::EXE_SUFFIX));
    // A second run of Cargo finds the link of the first. A copy onto that link would empty this binary.
    let made = match fs::remove_file(&file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        // A link costs no space. A copy serves where the directories are on two volumes.
        _ => env::current_exe().and_then(|exe| fs::hard_link(&exe, &file).or_else(|_| fs::copy(&exe, &file).map(drop))),
    };
    match made {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("oracle: {}: {error}", file.display());
            ExitCode::FAILURE
        }
    }
}

/// A JSON value: the oracle reads many fields per document.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    /// An unsigned integer, or `u64::MAX` for another number.
    Number(u64),
    Text(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let invalid = |error: subrosa::format::json::Error| format!("JSON: {}", error.message());
        let mut reader = Reader::new(text.as_bytes()).map_err(invalid)?;
        let event = reader.next_event().map_err(invalid)?;
        Self::value(&mut reader, event).map_err(invalid)
    }

    fn value(reader: &mut Reader<'_>, event: Option<Event<'_>>) -> Result<Self, subrosa::format::json::Error> {
        Ok(match event {
            Some(Event::ObjectStart) => {
                let mut members = Vec::new();
                while let Some(Event::Key(key)) = reader.next_event()? {
                    let event = reader.next_event()?;
                    members.push((key.decode().into_owned(), Self::value(reader, event)?));
                }
                Self::Object(members)
            }
            Some(Event::ArrayStart) => {
                let mut items = Vec::new();
                loop {
                    match reader.next_event()? {
                        Some(Event::ArrayEnd) | None => break,
                        event => items.push(Self::value(reader, event)?),
                    }
                }
                Self::Array(items)
            }
            Some(Event::Str(text)) => Self::Text(text.decode().into_owned()),
            Some(Event::Number(number)) => Self::Number(number.as_u64().unwrap_or(u64::MAX)),
            Some(Event::Bool(value)) => Self::Bool(value),
            _ => Self::Null,
        })
    }

    /// The member `key`, or null.
    pub(crate) fn get(&self, key: &str) -> &Self {
        match self {
            Self::Object(members) => members
                .iter()
                .find(|(name, _)| name == key)
                .map_or(&Self::Null, |(_, value)| value),
            _ => &Self::Null,
        }
    }

    pub(crate) fn items(&self) -> &[Self] {
        match self {
            Self::Array(items) => items,
            _ => &[],
        }
    }

    fn texts(&self) -> Vec<String> {
        self.items().iter().map(|item| item.text().to_owned()).collect()
    }

    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            _ => "",
        }
    }

    pub(crate) const fn number(&self) -> u64 {
        match self {
            Self::Number(number) => *number,
            _ => u64::MAX,
        }
    }

    const fn is_true(&self) -> bool {
        matches!(self, Self::Bool(true))
    }

    pub(crate) const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, path::Path};

    use super::Crate;

    /// A search path of a run names the package whose build script printed it, so that the oracle can tell whether the
    /// control graph reaches that package (`Graph::reaches`). Catches a search path that names no package, which hid
    /// the run of aws-lc-sys behind the TLS that resolver 1 gives reqwest-middleware 0.5.2 under Cargo alone.
    #[test]
    fn a_search_path_of_a_run_names_its_package() {
        let run = |args: &[&str], env: &[(&str, &str)]| {
            let args = args.iter().map(|arg| (*arg).to_owned()).collect();
            (
                args,
                env.iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
            )
        };
        let out = "/work/target/debug/build/aws-lc-sys-1/out";
        let runs = vec![
            run(
                &["--crate-name", "aws_lc_sys", "src/lib.rs"],
                &[
                    ("CARGO_CRATE_NAME", "aws_lc_sys"),
                    ("CARGO_PKG_NAME", "aws-lc-sys"),
                    ("OUT_DIR", out),
                ],
            ),
            run(
                &["--crate-name", "app", "src/lib.rs", "-L", &format!("native={out}")],
                &[("CARGO_CRATE_NAME", "app"), ("CARGO_PKG_NAME", "app")],
            ),
        ];
        let crates = super::crates(runs, &[Path::new("/work/root"), Path::new("/work/vendor")], |_| {
            Default::default()
        });
        let links: Vec<&Vec<String>> = crates.as_ref().unwrap().iter().map(|krate| &krate.links).collect();
        assert_eq!(
            links,
            [&Vec::<String>::new(), &vec!["-L native=<out:aws-lc-sys>".to_owned()]]
        );
    }

    /// Contract: the oracle reads the report of a harness as libtest writes it, and compares the harnesses of the two
    /// tools by it. A harness can report one name two times, and a harness that ends before its suite event has only
    /// its end to compare. Catches the oracle that refused such a harness of subrosa before it ran the harness of
    /// Cargo, and called the crate a difference of subrosa (bytesize, criterion, and semver-parser on 2026-12-07).
    /// Oracle: the events that the harness of bytesize 2.7.0 wrote under Cargo 1.102, with a shorter name, and the
    /// suite event of libtest.
    #[test]
    fn a_harness_report_keeps_each_outcome_and_an_incomplete_end() {
        let read = |log: &str, ended: &str, codes| super::tested(log.as_bytes(), ended, codes).unwrap();
        let twice = "{ \"type\": \"suite\", \"event\": \"started\", \"test_count\": 2 }\n\
                     { \"type\": \"test\", \"event\": \"started\", \"name\": \"display::tests::iec\" }\n\
                     { \"type\": \"test\", \"event\": \"started\", \"name\": \"display::tests::iec\" }\n\
                     { \"type\": \"test\", \"name\": \"display::tests::iec\", \"event\": \"ok\" }\n\
                     { \"type\": \"test\", \"name\": \"display::tests::iec\", \"event\": \"ok\" }\n\
                     { \"type\": \"suite\", \"event\": \"ok\", \"passed\": 2, \"failed\": 0, \"ignored\": 0, \
                     \"measured\": 0, \"filtered_out\": 0, \"exec_time\": 0.01 }\n";
        let name = |name: &str| name.to_owned();
        assert_eq!(
            read(twice, "it exited with code 0", (true, false)),
            BTreeMap::from([(name("display::tests::iec"), vec![name("ok"), name("ok")])])
        );
        let cut = "{ \"type\": \"test\", \"name\": \"a\", \"event\": \"ok\" }\n";
        let end = "no complete libtest report (it exited with code 2, outcomes [1, 0, 0], suite None)";
        assert_eq!(
            read(cut, "it exited with code 2", (false, false)),
            BTreeMap::from([(String::new(), vec![name(end)]), (name("a"), vec![name("ok")])])
        );
    }

    /// The profile of a compile holds each `-C` option as rustc takes it, with the defaults of the codegen options of
    /// the rustc book. Cargo gives an option only when it differs from that default, and subrosa gives each. A wrong
    /// default reports each crate of a project, or hides the difference of a profile that sets `opt-level`.
    #[test]
    fn profile_takes_the_defaults_of_rustc() {
        let profile = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            Vec::from_iter(Crate::of(&args, BTreeMap::new()).profile)
        };
        let dev = [
            "debug-assertions=on",
            "debuginfo=2",
            "opt-level=0",
            "overflow-checks=on",
            "panic=unwind",
            "strip=none",
        ];
        // A crate of the dev profile, as Cargo and subrosa give it.
        assert_eq!(profile(&["-C", "embed-bitcode=no", "-C", "debuginfo=2"]), dev);
        let sr = [
            "-C",
            "opt-level=0",
            "-C",
            "debuginfo=full",
            "-C",
            "panic=unwind",
            "-C",
            "debug-assertions=on",
            "-C",
            "overflow-checks=on",
        ];
        assert_eq!(profile(&sr), dev);
        // An `opt-level` above 0 turns the debug assertions off, and the overflow checks follow them. A switch with no
        // value is on.
        let release = [
            "debug-assertions=off",
            "debuginfo=0",
            "opt-level=3",
            "overflow-checks=off",
            "panic=unwind",
            "strip=none",
        ];
        assert_eq!(profile(&["-C", "opt-level=3"]), release);
        let checked = ["-C", "opt-level=3", "-C", "overflow-checks"];
        assert_eq!(profile(&checked)[3], "overflow-checks=on");
        // The rustc book, on `wasm32-unknown-unknown`: a panic aborts by default.
        assert_eq!(profile(&["--target", "wasm32-unknown-unknown"])[4], "panic=abort");
    }
}
