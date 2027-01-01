//! rustc options in the `rustflags` of a profile or of a `[target]` entry, read
//! as rustc reads its command line (getopts over
//! `rustc_session::config::rustc_optgroups`). Also the home of each option that
//! belongs in another place, and the legacy `--cfg` of a
//! `[target]` entry.
//!
//! Short options cluster (`-gO`). The first one that takes a value takes the
//! rest of its argument. If nothing is left, it takes the next argument,
//! whatever it starts with. A long option takes its value after `=` or as the
//! next argument. `--` ends the options. Codegen keys match with `_` for `-`.

use std::ops::RangeInclusive;

use super::TargetFlags;
use crate::{
    cli::surface::Legacy,
    diagnostic::Diagnostic,
    format::{
        cfg::{Class, class, declaration, setting},
        toml,
    },
};

/// Short options that take a value. Each other short option is a flag.
const SHORT_VALUE: &[char] = &['A', 'C', 'D', 'F', 'L', 'W', 'Z', 'j', 'l', 'o'];

/// Long options that take a value. Each other long option is a flag.
const LONG_VALUE: &[&str] = &[
    "allow",
    "cap-lints",
    "cfg",
    "check-cfg",
    "codegen",
    "color",
    "crate-name",
    "crate-type",
    "deny",
    "diagnostic-width",
    "edition",
    "emit",
    "error-format",
    "explain",
    "extern",
    "forbid",
    "force-warn",
    "jobs",
    "jobs-backend",
    "jobs-frontend",
    "jobs-linker",
    "json",
    "out-dir",
    "print",
    "remap-path-prefix",
    "remap-path-scope",
    "sysroot",
    "target",
    "warn",
];

/// Options subrosa sets for every invocation: the crate's identity, its inputs
/// and outputs, and how rustc reports.
const SET_BY_TS: &[&str] = &[
    "V",
    "color",
    "crate-name",
    "crate-type",
    "diagnostic-width",
    "emit",
    "error-format",
    "explain",
    "extern",
    "h",
    "help",
    "json",
    "o",
    "out-dir",
    "print",
    "sysroot",
    "target",
    "test",
    "v",
    "verbose",
    "version",
];

/// Codegen keys with a profile key, and that key.
const PROFILE: &[(&str, &str)] = &[
    ("codegen-units", "codegen-units"),
    ("debug-assertions", "debug-assertions"),
    ("debuginfo", "debug"),
    ("force-frame-pointers", "frame-pointers"),
    ("lto", "lto"),
    ("opt-level", "opt-level"),
    ("overflow-checks", "overflow-checks"),
    ("panic", "panic"),
    ("strip", "strip"),
];

/// Where an option belongs instead of `rustflags`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Home {
    /// A profile key.
    Profile(&'static str),
    /// Another manifest place, in prose.
    Manifest(&'static str),
    /// subrosa sets it for every invocation.
    Sr,
    /// No place, because it fits one machine: `target-cpu=native`.
    Machine,
}

/// An option in `rustflags` that belongs elsewhere.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Misplaced {
    /// The option as written, such as `-C panic` or `--cfg`.
    pub(super) option: String,
    /// The argument that decides it: a codegen option's value, otherwise the option.
    pub(super) index: usize,
    pub(super) home: Home,
    /// The option's value, for options other than codegen, whose key is in `option`.
    pub(super) value: Option<String>,
}

/// Every option in `args` that has a home other than `rustflags`.
pub(super) fn misplaced<'a>(args: impl Iterator<Item = &'a str>) -> impl Iterator<Item = Misplaced> {
    placed(args).filter_map(|placed| placed.home)
}

/// One option in `rustflags`, as rustc reads it, with its home when that is not `rustflags`.
pub(crate) struct Placed<'a> {
    /// The arguments that hold it.
    pub(crate) args: RangeInclusive<usize>,
    /// Its name, such as `C` or `cfg`.
    pub(crate) name: &'a str,
    /// Its value, such as `opt-level=3` or `tokio_unstable`.
    pub(crate) value: Option<&'a str>,
    pub(crate) home: Option<Misplaced>,
}

/// Each option in `args`, in order.
pub(crate) fn placed<'a>(args: impl Iterator<Item = &'a str>) -> impl Iterator<Item = Placed<'a>> {
    options(args).map(|flag| Placed {
        args: flag.at..=flag.value.map_or(flag.at, |(_, index)| index),
        name: flag.name,
        value: flag.value.map(|(value, _)| value),
        home: classify(flag.dashes, flag.name, flag.value, flag.at),
    })
}

/// Whether `args` give rustc a search directory or library (`-L`, `-l`). Dep-info names neither.
pub(crate) fn searches<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    options(args).any(|flag| flag.dashes == "-" && matches!(flag.name, "L" | "l"))
}

/// A portable option selects a fixed CPU, compiler pass or numeric link setting. Account for every argument.
pub(crate) fn portable<'a>(args: impl ExactSizeIterator<Item = &'a str>) -> bool {
    let count = args.len();
    let mut next = 0;
    let identifier = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    for flag in options(args) {
        let Some((value, last)) = flag.value else { return false };
        if flag.at != next || !matches!((flag.dashes, flag.name), ("-", "C") | ("--", "codegen")) {
            return false;
        }
        let accepted = match value.split_once('=') {
            Some(("target-cpu" | "target_cpu", cpu)) => identifier(cpu) && !cpu.eq_ignore_ascii_case("native"),
            Some(("passes", passes)) => passes.split(' ').all(identifier),
            Some(("link-arg" | "link_arg", "--fatal-warnings")) => true,
            Some(("link-arg" | "link_arg", arg)) => arg
                .strip_prefix("-Ttext=0x")
                .is_some_and(|address| u64::from_str_radix(address, 16).is_ok()),
            _ => false,
        };
        if !accepted {
            return false;
        }
        next = last + 1;
    }
    next == count
}

/// Whether the project sets which source paths the compiler remaps.
pub(crate) fn remaps<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    options(args).any(|flag| {
        flag.dashes == "--" && matches!(flag.name, "remap-path-prefix" | "remap-path-scope")
            || (flag.dashes, flag.name) == ("-", "Z")
                && flag
                    .value
                    .is_some_and(|(value, _)| value.starts_with("remap-cwd-prefix="))
    })
}

/// The last codegen backend that `-Z` selects, in rustc option order.
pub(crate) fn backend<'a>(args: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    options(args)
        .filter(|flag| (flag.dashes, flag.name) == ("-", "Z"))
        .filter_map(|flag| flag.value?.0.split_once('='))
        .filter_map(|(name, value)| matches!(name, "codegen-backend" | "codegen_backend").then_some(value))
        .last()
}

/// The codegen options that rustc reads from `args`, in command-line order.
fn codegen_options<'a>(args: impl Iterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    options(args)
        .filter(|flag| matches!((flag.dashes, flag.name), ("-", "C") | ("--", "codegen")))
        .filter_map(|flag| flag.value.map(|(value, _)| value))
}

/// Whether the project supplies link options whose interpretation belongs to its native linker.
pub(crate) fn link_options<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    codegen_options(args).any(|option| option.starts_with("link"))
}

/// Whether rustc must choose the linker program from the project's settings.
pub(crate) fn selects_linker<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    codegen_options(args)
        .filter_map(|option| option.split_once('='))
        .any(|(name, _)| {
            matches!(
                name,
                "linker"
                    | "linker-flavor"
                    | "linker_flavor"
                    | "linker-features"
                    | "linker_features"
                    | "link-self-contained"
                    | "link_self_contained"
            )
        })
}

/// Whether `args` set a linker or debug-output policy that the Mac incremental link must preserve.
pub(crate) fn custom_link<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    codegen_options(args).any(output_policy)
}

/// Whether the codegen option `option` selects the linker, its arguments, or the files of the debug information.
pub(crate) fn output_policy(option: &str) -> bool {
    option.starts_with("link") || option.starts_with("split")
}

/// Whether `args` set a link policy that the entry of the MSVC linker does not serve. The entry starts the linker in another
/// directory. So it takes a file, which gets its full path, and an option with no path.
pub(crate) fn custom_msvc_link<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    const PLAIN: [&str; 4] = ["defaultlib", "delayload", "nodefaultlib", "stack"];
    let served = |argument: &str| match argument.strip_prefix(['/', '-']) {
        Some(option) => {
            let (name, value) = option.split_once(':').unwrap_or((option, ""));
            PLAIN.iter().any(|plain| name.eq_ignore_ascii_case(plain)) && !value.contains(['/', '\\'])
        }
        None => !argument.starts_with('@'),
    };
    codegen_options(args).any(|option| match option.split_once('=') {
        Some(("link-arg" | "link_arg" | "link-args" | "link_args", arguments)) => !arguments.split(' ').all(served),
        _ => output_policy(option),
    })
}

/// Returns the last split-debug setting that Cargo can export and whether any argument remains unrepresented.
pub(crate) fn split_debug<'a>(args: impl ExactSizeIterator<Item = &'a str>) -> (Option<&'a str>, bool) {
    let mut remaining = args.len();
    let mut layout = None;
    let mut previous = None;
    for flag in options(args) {
        let clustered = previous.replace(flag.at) == Some(flag.at);
        if matches!((flag.dashes, flag.name), ("-", "C") | ("--", "codegen"))
            && let Some((option, last)) = flag.value
            && let Some(("split-debuginfo" | "split_debuginfo", value @ ("off" | "packed" | "unpacked"))) =
                option.split_once('=')
        {
            layout = Some(value);
            // Another short option in the same word still needs the rustflags diagnostic.
            remaining -= last - flag.at + usize::from(!clustered);
        }
    }
    (layout, remaining != 0)
}

/// A `--cfg` of each crate of a target, a legacy form, as `RUSTFLAGS` of Cargo gives it.
pub(crate) const GLOBAL_CFG: Legacy = Legacy {
    form: "`--cfg <name>` in `[target.\"<platform>\"] rustflags`",
    code: "SR1023",
    way: "write `x = { cfg = [\"<name>\"] }` on the entry of each package `x` that reads the cfg: only those crates and \
          their dependents compile with it, so each other crate shares its result with each project of the machine",
};

/// Each legacy `--cfg` of `args`, in order.
pub(crate) fn cfgs<'a>(args: impl Iterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    options(args)
        .filter(|flag| (flag.dashes, flag.name) == ("--", "cfg"))
        .filter_map(|flag| flag.value.map(|(value, _)| value))
        .filter(|value| custom(value))
}

/// Whether `cfg` is a cfg that a project can set: a name that rustc does not define, alone or with a value.
pub(super) fn custom(cfg: &str) -> bool {
    setting(cfg).is_some_and(|(name, _)| class(name) == Class::Custom)
}

/// SR1023 for each legacy `--cfg` of each `[target]` entry of `targets`: it reaches each crate of each
/// target where the entry holds.
pub(crate) fn global(targets: &[TargetFlags]) -> Vec<Diagnostic> {
    let mut warnings = Vec::new();
    for entry in targets {
        for name in cfgs(entry.rustflags.iter().map(String::as_str)) {
            let message = format!(
                "`--cfg {name}` of `[target.\"{}\"]` reaches each crate",
                entry.condition
            );
            let note = "each crate of a target where the entry holds compiles with it, so no crate shares its result \
                        with another project";
            warnings.push(GLOBAL_CFG.warning(message, note, name));
        }
    }
    warnings
}

/// One option in `rustflags`, as rustc reads it.
struct Flag<'a> {
    /// `-` or `--`.
    dashes: &'static str,
    name: &'a str,
    /// Its value, with the index of the argument that holds it.
    value: Option<(&'a str, usize)>,
    /// The index of its own argument.
    at: usize,
}

/// Each option in `args`, as rustc reads it.
fn options<'a>(args: impl Iterator<Item = &'a str>) -> impl Iterator<Item = Flag<'a>> {
    let mut args = args.enumerate().map(|(index, arg)| (arg, index));
    let mut shorts = "";
    let mut at = 0;
    std::iter::from_fn(move || {
        loop {
            if let Some(first) = shorts.chars().next() {
                let (name, rest) = shorts.split_at(first.len_utf8());
                shorts = rest;
                let value = if SHORT_VALUE.contains(&first) {
                    match std::mem::take(&mut shorts) {
                        "" => args.next(),
                        text => Some((text, at)),
                    }
                } else {
                    None
                };
                return Some(Flag {
                    dashes: "-",
                    name,
                    value,
                    at,
                });
            }
            let (arg, index) = args.next()?;
            at = index;
            if arg == "--" {
                return None;
            }
            if let Some(long) = arg.strip_prefix("--") {
                let (name, value) = match long.split_once('=') {
                    Some((name, value)) => (name, Some((value, at))),
                    None if LONG_VALUE.contains(&long) => (long, args.next()),
                    None => (long, None),
                };
                return Some(Flag {
                    dashes: "--",
                    name,
                    value,
                    at,
                });
            }
            shorts = arg.strip_prefix('-').unwrap_or_default();
        }
    })
    .fuse()
}

/// Where option `name` (after `dashes`, at argument `at`) belongs, if not in `rustflags`.
fn classify(dashes: &str, name: &str, value: Option<(&str, usize)>, at: usize) -> Option<Misplaced> {
    let home = match name {
        "cfg" => Home::Manifest("the `cfg` of a profile or of a dependency"),
        "check-cfg" => Home::Manifest("`[cfg]`"),
        "A" | "allow" | "W" | "warn" | "force-warn" | "D" | "deny" | "F" | "forbid" | "cap-lints" => {
            Home::Manifest("`[lints]`")
        }
        "edition" => Home::Manifest("`edition`"),
        "O" => Home::Profile("opt-level"),
        "g" => Home::Profile("debug"),
        "C" | "codegen" => return codegen(dashes, name, value?),
        "Z" => {
            let (value, index) = value?;
            let key = value.split_once('=').map_or(value, |(key, _)| key);
            return (key == "sanitizer").then(|| Misplaced {
                option: format!("{dashes}{name} sanitizer"),
                index,
                home: Home::Manifest("the option `--sanitize`"),
                value: None,
            });
        }
        name if SET_BY_TS.contains(&name) => Home::Sr,
        _ => return None,
    };
    Some(Misplaced {
        option: format!("{dashes}{name}"),
        index: at,
        home,
        value: value.map(|(value, _)| value.to_owned()),
    })
}

/// Where codegen option `key[=setting]` (the value at argument `index`) belongs, if not in `rustflags`.
fn codegen(dashes: &str, name: &str, (value, index): (&str, usize)) -> Option<Misplaced> {
    let (key, setting) = value
        .split_once('=')
        .map_or((value, None), |(key, setting)| (key, Some(setting)));
    let key = key.replace('_', "-");
    let home = match PROFILE.iter().find(|(codegen, _)| *codegen == key) {
        Some(&(_, profile)) => Home::Profile(profile),
        None if matches!(key.as_str(), "metadata" | "extra-filename" | "incremental") => Home::Sr,
        None if key == "target-cpu" && setting == Some("native") => Home::Machine,
        None if key == "instrument-coverage" => {
            Home::Manifest("the built-in profile `coverage` (`sr test --coverage`)")
        }
        None => return None,
    };
    Some(Misplaced {
        option: format!("{dashes}{name} {key}"),
        index,
        home,
        value: None,
    })
}

/// The note that names the home of a misplaced option.
pub(crate) fn home(Misplaced { option, home, .. }: &Misplaced) -> String {
    let home = match home {
        Home::Profile(key) => format!("the profile key `{key}`"),
        Home::Manifest(home) => (*home).to_owned(),
        Home::Sr => "nowhere: subrosa sets it for each invocation".to_owned(),
        Home::Machine => format!("nowhere, because it fits one machine. Instead, {}", shared_cpu(None)),
    };
    format!("the home of `{option}` is {home}")
}

/// The help for `target-cpu=native` in the `rustflags` of the `[target]` entry `platform`, or of each target for `None`:
/// the line that a team can commit. Its CPU fits the target, so it can differ from the CPU of this machine. For each
/// target, a Mac with Apple silicon names Linux, because rustc compiles for the first of these Macs by default.
pub(super) fn shared_cpu(platform: Option<&str>) -> String {
    const APPLE: &str = "aarch64-apple-darwin";
    let host = crate::toolchain::host();
    let own = host.as_deref().unwrap_or_default();
    let apple = platform.is_none() && own == APPLE;
    let target = platform.unwrap_or(if apple { "x86_64-unknown-linux-gnu" } else { own });
    if target == APPLE {
        return "leave it out: rustc compiles for `apple-m1` by default, and each Mac with Apple silicon runs that code"
            .to_owned();
    }
    let (cpu, machines) = match target.split_once('-') {
        Some(("x86_64", _)) => ("x86-64-v3", "each x86-64 machine with AVX2"),
        Some(("aarch64", system)) if system.contains("linux") => {
            ("neoverse-n1", "each Arm server with a Neoverse core")
        }
        _ => {
            return "name a CPU that each machine of the target has in its place, such as `x86-64-v3` for x86-64 or \
                    `neoverse-n1` for Arm servers, or leave it out"
                .to_owned();
        }
    };
    let default = if apple {
        ". A Mac with Apple silicon needs no flag, because rustc compiles for `apple-m1` by default"
    } else {
        ""
    };
    format!(
        "write `rustflags = [\"-C\", \"target-cpu={cpu}\"]` in `[target.{target}]`, or leave it out: {machines} runs that \
         code{default}"
    )
}

/// The note of each option of `args` that has a home other than `rustflags`.
pub(crate) fn homes<'a>(args: impl Iterator<Item = &'a str>) -> impl Iterator<Item = String> {
    misplaced(args).map(|misplaced| home(&misplaced))
}

/// The typed spelling of a misplaced `--cfg` or lint-level option with a
/// plain value, for the diagnostic's help.
pub(super) fn rewrite(option: &str, value: Option<&str>) -> Option<String> {
    let value = value?;
    let level = match option {
        "--cfg" => {
            return setting(value).map(|cfg| {
                let (value, declared) = (toml::quote(value), declaration(cfg));
                format!(
                    "write `cfg = [{value}]` in the profile for each crate, or pass it to the crate that reads it, \
                     `<dependency> = {{ cfg = [{value}] }}`, and declare `{declared}` in that package's `[cfg]`"
                )
            });
        }
        "-A" | "--allow" => "allow",
        "-W" | "--warn" => "warn",
        "--force-warn" if value != "warnings" => "force-warn",
        "--cap-lints" if super::cargo::LINT_LEVELS.contains(&value) => {
            return Some(format!("write `cap-lints = \"{value}\"` in `[lints]`"));
        }
        "-D" | "--deny" => "deny",
        "-F" | "--forbid" => "forbid",
        _ => return None,
    };
    let lint = value.replace('-', "_");
    Some(match lint.split_once("::") {
        Some((tool, name)) => format!("write `{name} = \"{level}\"` in `[lints.{tool}]`"),
        None => format!("write `{lint} = \"{level}\"` in `[lints]`"),
    })
}
