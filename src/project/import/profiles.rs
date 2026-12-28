//! The profiles of the native manifests: from the profiles of Cargo and the flags of rustc of its configuration.

use super::table;
use super::{APART, Line, Text, legacy, line, row_line, words};
use crate::{
    format::{
        cfg::{self, Condition},
        toml::{Document, Node, Table, Value, key, quote, string_array},
    },
    project::{
        GLOBAL_CFG,
        cargo::{CargoLint, LINT_LEVELS, Setting},
        manifest::{BUILTIN_PROFILES, THIRD_PARTY},
        rustflags::{Home, Placed},
    },
};
use std::fmt::Write as _;

/// The profiles of one file of Cargo: each name with its settings.
pub(super) type Profiles = [(String, Vec<(String, Setting)>)];

/// The profiles of each file of Cargo that a build reads, each with the name of its file, from the lowest precedence.
type Sources<'s> = [(&'s str, &'s Profiles)];

/// A setting of a profile: the file that sets it, its key, and its value.
type ProfileSetting<'s> = (&'s str, &'s str, &'s Setting);

/// The profile keys that the flags of rustc set: each native key, its native value,
/// and whether the `deps` and `host` tables take it too.
type FlagKeys = [(&'static str, String, bool)];

/// One imported target table, with the original platform spelling.
#[derive(Default)]
pub(super) struct Target {
    pub(super) platform: String,
    pub(super) linker: Option<String>,
    pub(super) rustflags: Vec<String>,
    pub(super) runner: Vec<String>,
}

/// What the flags of rustc of the configuration file of the root give the native manifests:
/// each flag in the home of its class.
#[derive(Default)]
pub(super) struct Committed {
    /// The root `[target]` entries in Cargo order.
    pub(super) entries: Vec<Target>,
    /// The profile keys of `build.rustflags`.
    pub(super) keys: Vec<(&'static str, String, bool)>,
    /// The lints of `build.warnings`, `build.rustflags` and `build.rustdocflags`, which the root `[lints]` take.
    pub(super) lints: Vec<CargoLint>,
    /// A trial cannot compare the original project if import omits a lint option.
    pub(super) omitted_lint: Option<String>,
    /// The cfgs that `--check-cfg` declares, which the `[cfg]` of each package takes.
    pub(super) checks: Vec<String>,
}

/// The flags of rustc of the configuration file `file` of the root: `build.rustflags`, and each
/// `target.<platform>.rustflags` and `target.<platform>.linker`. Also `build.warnings`, the lints of
/// `build.rustdocflags`, and each `target.<platform>.runner`. Each flag that has no native home, or another meaning there,
/// gets a line. Cargo takes the flags of a target name first, then those of
/// each `cfg(…)` in the order of its text, so the entries keep that order. `build.rustflags` joins `cfg(all())`.
pub(super) fn committed(file: &str, document: &Document<'_>, report: &mut Vec<Line>) -> Committed {
    let mut committed = Committed::default();
    let root = document.root();
    let mut platforms: Vec<(&str, &Table<'_>)> = (document.table(root, "target").ok().flatten().into_iter())
        .flat_map(|targets| document.entries(targets))
        .filter_map(|(key, node)| match &node.value {
            Value::Table(table) => Some((&*key.name, table)),
            _ => None,
        })
        .collect();
    platforms.sort_by(|(a, _), (b, _)| match (a.starts_with("cfg("), b.starts_with("cfg(")) {
        (true, true) => a.cmp(b),
        (a, b) => a.cmp(&b),
    });
    let unread = |key: &str| line("SR3002", file, format!("`{key}`"), "Cargo reads no such value");
    let mut build = Vec::new();
    let table = document.table(root, "build").ok().flatten();
    let of_build = |key: &str| table.and_then(|table| document.get(table, key));
    match of_build("warnings").map(|node| &node.value) {
        // Cargo takes `warn` with no key too.
        None => {}
        Some(Value::String(level)) if level == "warn" => {}
        Some(Value::String(level)) if matches!(&**level, "allow" | "deny") => {
            committed.lints.extend(lint_of(level, Some("warnings")));
        }
        Some(_) => report.push(unread("build.warnings")),
    }
    if let Some(node) = of_build("rustflags") {
        let key = "build.rustflags";
        match words(document, &node.value) {
            Some(args) => build = classified(&args, (file, key, None), (&mut committed, report)),
            None => report.push(unread(key)),
        }
        if platforms
            .iter()
            .any(|(_, table)| document.get(table, "rustflags").is_some())
        {
            let why = "subrosa adds it to the flags of each `[target]` entry that holds, where Cargo takes only those of the \
                       target";
            report.push(line("SR3004", file, format!("`{key}`"), why));
        }
    }
    if let Some(node) = of_build("rustdocflags") {
        match words(document, &node.value) {
            Some(args) => documented(&args, file, (&mut committed, report)),
            None => report.push(unread("build.rustdocflags")),
        }
    }
    for (platform, table) in platforms {
        let Some(native) = platform_of(platform, file, report) else {
            continue;
        };
        let mut kept = Vec::new();
        let linker = document.get(table, "linker").and_then(|node| match &node.value {
            Value::String(program) => Some(program.to_string()),
            _ => {
                report.push(unread(&format!("target.{platform}.linker")));
                None
            }
        });
        if let Some(node) = document.get(table, "rustflags") {
            let key = format!("target.{platform}.rustflags");
            match words(document, &node.value) {
                Some(args) => kept.extend(classified(&args, (file, &key, Some(&native)), (&mut committed, report))),
                None => report.push(unread(&key)),
            }
        }
        let runner = document
            .get(table, "runner")
            .and_then(|node| runner(document, node, (file, platform), report));
        if linker.is_some() || !kept.is_empty() || runner.is_some() {
            committed.entries.push(Target {
                platform: native,
                linker,
                rustflags: kept,
                runner: runner.unwrap_or_default(),
            });
        }
    }
    if !build.is_empty() {
        let all = "cfg(all())";
        match committed.entries.iter_mut().find(|entry| entry.platform == all) {
            Some(entry) => drop(entry.rustflags.splice(0..0, build)),
            None => {
                let after = |platform: &str| platform.starts_with("cfg(") && platform > all;
                let at = (committed.entries.iter()).position(|entry| after(&entry.platform));
                committed.entries.insert(
                    at.unwrap_or(committed.entries.len()),
                    Target {
                        platform: all.to_owned(),
                        rustflags: build,
                        ..Target::default()
                    },
                );
            }
        }
    }
    committed
}

/// The words of `target.<platform>.runner` of the configuration file `file` of the root, with the value `node`, as the
/// `runner` of the native entry: its program, then its arguments. `None` with the line of a value that Cargo does not
/// read.
fn runner(
    document: &Document<'_>,
    node: &Node<'_>,
    (file, platform): (&str, &str),
    report: &mut Vec<Line>,
) -> Option<Vec<String>> {
    let what = format!("`target.{platform}.runner`");
    let words = words(document, &node.value).filter(|words| words.first().is_some_and(|program| !program.is_empty()));
    report.push(match (&words, table::config(&["target", platform, "runner"])) {
        (Some(_), Some(row)) => row_line(row, file, what),
        _ => line("SR3002", file, what, "Cargo reads no such value"),
    });
    words
}

/// The native platform of a `[target]` entry of the configuration of Cargo: the key as written, or with each build name
/// at its default of rustc, which a SR3004 line names. `None` for a platform with a custom name, which a
/// native condition cannot hold, or with no meaning, each with its SR3002 line.
fn platform_of(platform: &str, file: &str, report: &mut Vec<Line>) -> Option<String> {
    let what = format!("`target.{platform}`");
    let Ok(condition) = Condition::parse(platform) else {
        report.push(line("SR3002", file, what, "Cargo reads no such platform"));
        return None;
    };
    let native = condition.with_defaults();
    let mut builds = Vec::new();
    let mut custom = false;
    if let (Condition::Cfg(written), Condition::Cfg(lowered)) = (&condition, &native) {
        written.options(&mut |name, value| {
            if cfg::build_default(name, value).is_some() && !builds.contains(&name) {
                builds.push(name);
            }
        });
        lowered.options(&mut |name, _| custom |= cfg::class(name) != cfg::Class::Platform);
    }
    if custom {
        let why = "a native `[target]` condition names platform facts alone";
        report.push(line("SR3002", file, what, why));
        return None;
    }
    for name in &builds {
        let why = "native has no build name in a platform, so it takes the default of rustc";
        report.push(line("SR3004", file, format!("`{name}` in `target.{platform}`"), why));
    }
    Some(match builds.is_empty() {
        true => platform.to_owned(),
        false => native.to_string(),
    })
}

/// The flags of `args` of the key `key` of `file` that stay in the `[target]` entry of `platform`, in order. Each other
/// flag goes to its home in `committed`. With no platform, `args` are those of
/// `build.rustflags`: a profile flag and a lint flag then have a native home.
fn classified(
    args: &[String],
    (file, key, platform): (&str, &str, Option<&str>),
    (committed, report): (&mut Committed, &mut Vec<Line>),
) -> Vec<String> {
    let mut kept = vec![true; args.len()];
    for placed in crate::project::rustflags::placed(args.iter().map(String::as_str)) {
        let what = format!("`{}` of `{key}`", args[placed.args.clone()].join(" "));
        let (stays, line) = taken(&placed, (file, what, platform), committed);
        report.extend(line);
        if !stays {
            kept[placed.args.clone()].fill(false);
        }
    }
    (args.iter().zip(kept))
        .filter(|(_, kept)| *kept)
        .map(|(arg, _)| arg.clone())
        .collect()
}

/// The flags `args` of rustdoc of the key `build.rustdocflags` of `file`. A lint goes to the root `[lints]`, unless a flag
/// of rustc gives it another level. The line of the key names the way of each other flag.
fn documented(args: &[String], file: &str, (committed, report): (&mut Committed, &mut Vec<Line>)) {
    let mut stays = false;
    for placed in crate::project::rustflags::placed(args.iter().map(String::as_str)) {
        let lint = lint_of(placed.name, placed.value);
        let held = (committed.lints.iter())
            .find(|held| (lint.as_ref()).is_some_and(|lint| held.tool == lint.tool && held.name == lint.name));
        match (lint, held) {
            (Some(lint), None) => {
                let what = format!("`{}` of `build.rustdocflags`", args[placed.args].join(" "));
                let why = "it goes to the root `[lints]`, which hold for each compile and for each page";
                report.push(line("SR3004", file, what, why));
                committed.lints.push(lint);
            }
            (Some(lint), Some(held)) if held.level == lint.level => {}
            _ => stays = true,
        }
    }
    if stays && let Some(row) = table::config(&["build", "rustdocflags"]) {
        report.push(row_line(row, file, "`build.rustdocflags`".to_owned()));
    }
}

/// Whether the flag `placed` of rustc, `what` of `file`, stays in the `[target]` entry of `platform`, and its line. A
/// flag with a native home goes into `committed`.
fn taken(
    placed: &Placed<'_>,
    (file, what, platform): (&str, String, Option<&str>),
    committed: &mut Committed,
) -> (bool, Option<Line>) {
    let gone = |code: &'static str, why: &str| (false, Some(line(code, file, what.clone(), why)));
    let Some(misplaced) = &placed.home else {
        return (true, None);
    };
    match (misplaced.home, placed.name, platform) {
        (Home::Profile(key), _, None) => (false, Some(profile_key(key, placed, (file, what), committed))),
        (Home::Profile(_), ..) => gone(
            "SR3002",
            "a profile key holds for each target, so a flag of one target has no native home",
        ),
        (_, "cfg", _) => match placed.value.filter(|value| crate::project::rustflags::custom(value)) {
            Some(name) => (true, Some(legacy(&GLOBAL_CFG, file, what, name))),
            None => gone(
                "SR3002",
                "only `<name>` and `<name>=\"<value>\"` have a native home, with a name that rustc does not define",
            ),
        },
        (_, "check-cfg", _) => {
            let check = placed.value.unwrap_or_default();
            if !crate::project::check_cfg(check)
                .is_some_and(|(names, _, values)| names.iter().all(|name| cfg::declarable(name, !values.is_empty())))
            {
                return gone(
                    "SR3002",
                    "native `[cfg]` declares custom names or adds values to a cfg of rustc",
                );
            }
            committed.checks.push(check.to_owned());
            (false, None)
        }
        (_, "edition", _) => gone("SR3002", "the `edition` of each package holds it"),
        (Home::Manifest(_), level, None) => match lint_of(level, placed.value) {
            Some(lint) => {
                let same = |prior: &CargoLint| prior.tool == lint.tool && prior.name == lint.name;
                if lint.name == "cap-lints"
                    || !committed
                        .lints
                        .iter()
                        .any(|prior| same(prior) && matches!(prior.level.as_str(), "forbid" | "force-warn"))
                {
                    committed.lints.retain(|prior| !same(prior));
                    committed.lints.push(lint);
                }
                (false, None)
            }
            None => {
                committed.omitted_lint.get_or_insert_with(|| format!("{file}: {what}"));
                gone("SR3002", "native lints have no such level")
            }
        },
        (Home::Manifest(_), level, _) => {
            if lint_of(level, placed.value).is_some() {
                committed.omitted_lint.get_or_insert_with(|| format!("{file}: {what}"));
            }
            gone(
                "SR3002",
                "the root `[lints]` hold for each target, so a lint flag of one target has no native home",
            )
        }
        (Home::Sr, ..) => gone("SR3008", "subrosa sets it for each invocation"),
        (Home::Machine, ..) => {
            let why = "it is machine-local, so no project holds it, and subrosa has no machine key for it yet";
            let mut line = line("SR3003", file, what, why);
            line.diagnostic = line.diagnostic.help(crate::project::rustflags::shared_cpu(platform));
            (false, Some(line))
        }
    }
}

/// The line of the profile flag `placed` of rustc, `what` of `file`, whose native profile key is `key`. Its key and
/// value go into `committed`: in each built-in profile, and in its `deps` and `host` tables, but for `panic` and `lto`.
fn profile_key(
    key: &'static str,
    placed: &Placed<'_>,
    (file, what): (&str, String),
    committed: &mut Committed,
) -> Line {
    let value = match placed.name {
        "O" => Some("3"),
        "g" => Some("2"),
        _ => placed
            .value
            .map(|codegen| codegen.split_once('=').map_or("", |(_, value)| value)),
    };
    let Some(value) = profile_value(key, value.filter(|value| !value.is_empty())) else {
        return line("SR3002", file, what, "native profiles have no such value");
    };
    let classes = !matches!(key, "panic" | "lto");
    let tables = if classes {
        " and in its `deps` and `host` tables"
    } else {
        ""
    };
    let why = format!("it becomes `{key} = {value}` in each built-in profile{tables}");
    committed.keys.retain(|(held, ..)| *held != key);
    committed.keys.push((key, value, classes));
    line("SR3004", file, what, &why)
}

/// The lint of the lint option `option` of rustc with the value `value`, such as `-D warnings` or `-W clippy::all`.
/// Return `None` for an unknown level or a missing value.
fn lint_of(option: &str, value: Option<&str>) -> Option<CargoLint> {
    let value = value?;
    let level = match option {
        "cap-lints" if LINT_LEVELS.contains(&value) => value,
        "force-warn" if value != "warnings" => "force-warn",
        "A" | "allow" => "allow",
        "W" | "warn" => "warn",
        "D" | "deny" => "deny",
        "F" | "forbid" => "forbid",
        _ => return None,
    };
    let lint = if option == "cap-lints" {
        option.to_owned()
    } else {
        value.replace('-', "_")
    };
    let (tool, name) = match lint.split_once("::") {
        Some((tool, name)) => (Some(tool.to_owned()), name.to_owned()),
        None => (None, lint),
    };
    Some(CargoLint {
        tool,
        name,
        level: level.to_owned(),
        priority: None,
        check_cfg: Vec::new(),
    })
}

/// The native value of the profile key `key` for the setting `value` of its flag of rustc, as rustc reads it: `None`
/// for a bare flag. `None` when native profiles have no such value.
fn profile_value(key: &str, value: Option<&str>) -> Option<String> {
    let flag = match value {
        None | Some("y" | "yes" | "on" | "true") => Some(true),
        Some("n" | "no" | "off" | "false") => Some(false),
        Some(_) => None,
    };
    match (key, value) {
        ("opt-level", Some(level @ ("0" | "1" | "2" | "3"))) => Some(level.to_owned()),
        ("opt-level", Some(level @ ("s" | "z"))) => Some(quote(level)),
        ("debug", Some("0")) => Some(quote("none")),
        ("debug", Some("1")) => Some(quote("limited")),
        ("debug", Some("2")) => Some(quote("full")),
        ("debug", Some(level)) => debug_level(level).map(quote),
        ("lto", Some(lto @ ("thin" | "fat"))) => Some(quote(lto)),
        ("lto", _) => flag.map(|on| quote(if on { "fat" } else { "off" })),
        ("codegen-units", Some(count)) => (count.parse::<u32>().ok())
            .filter(|&count| count > 0)
            .map(|count| count.to_string()),
        ("panic", Some(panic @ ("unwind" | "abort"))) => Some(quote(panic)),
        ("strip", Some("none")) => Some("false".to_owned()),
        ("strip", Some("symbols")) => Some("true".to_owned()),
        ("overflow-checks" | "debug-assertions" | "frame-pointers", _) => flag.map(|on| on.to_string()),
        _ => None,
    }
}

/// `[profile.<name>]` of the root from the profiles of `sources`: each file with its profiles, from the lowest
/// precedence. A setting of a later file takes the place of the same setting of an earlier one. Each line of a setting
/// names its file. A built-in profile holds each setting that it inherits. Each built-in profile also takes each key of
/// `flags`, which wins over a setting of a file, as the last flag on the command line of rustc wins. Each profile from
/// `dev` or `test` also gets the settings that Cargo gives its dependencies, in `[profile.<name>.deps]`, for each key that
/// `package."*"` does not set. A setting of `build-override` goes to `[profile.<name>.host]`, one of `package."*"` to
/// `[profile.<name>.packages."*"]`, and one of `package.<spec>` to `[profile.<name>.packages.<name>]`.
/// `fuzz` gives the files of the workspace that holds a package of `cargo fuzz init`, whose `[profile.release]`
/// gives the built-in `fuzz` the settings that `cargo fuzz build` keeps.
pub(super) fn profiles_text(
    (sources, fuzz): (&Sources<'_>, Option<&Sources<'_>>),
    (flags, line_tables): (&FlagKeys, bool),
    text: &mut Text,
    report: &mut Vec<Line>,
) {
    let mut profiles = merged(sources);
    // The chain of the built-in `coverage` goes on with `test`, so it takes each setting that the import writes there.
    // `cargo fuzz build` sets `RUSTFLAGS`, so Cargo reads no `rustflags` of its configuration there, and
    // the built-in `fuzz` takes none of their settings.
    for builtin in BUILTIN_PROFILES
        .iter()
        .filter(|&&builtin| !matches!(builtin, "coverage" | "fuzz"))
    {
        if !profiles.iter().any(|(name, _)| name == builtin) {
            profiles.push((builtin, Vec::new()));
        }
    }
    // `cargo fuzz build` builds in `release`. The workspace of its package can be another one, so its files give the
    // settings of `release` again.
    if let Some(files) = fuzz.filter(|_| !profiles.iter().any(|(name, _)| *name == "fuzz")) {
        // A file of its own workspace that the root does not read gives the line of each other profile.
        for &(file, list) in (files.iter()).filter(|(file, _)| !sources.iter().any(|(held, _)| held == file)) {
            for (name, _) in list.iter().filter(|(name, _)| name != "release") {
                report.push(line("SR3002", file, format!("`profile.{name}`"), APART));
            }
        }
        let release = (merged(files).into_iter())
            .find_map(|(name, settings)| (name == "release").then_some(settings))
            .unwrap_or_default();
        let mut kept = Vec::new();
        for &(file, setting, value) in release.iter().filter(|(_, setting, _)| fuzzed(setting, &release)) {
            let leaf = setting.rsplit('.').next().unwrap_or(setting);
            match native(leaf, value) {
                Some(_) => kept.push((file, setting, value)),
                // The line of `release` names a setting of a file that `release` reads too.
                None if sources.iter().any(|(held, _)| *held == file) => {}
                None => report.push(match table::manifest(&["profile", "release", leaf]) {
                    Some(row) => row_line(row, file, format!("`profile.release.{setting}`")),
                    None => line(
                        "SR3002",
                        file,
                        format!("`profile.release.{setting}`"),
                        "Cargo has no such key",
                    ),
                }),
            }
        }
        profiles.push(("fuzz", kept));
    }
    let flagged = |setting: &str| flags.iter().any(|(key, _, class)| *key == setting && *class);
    for &(name, ref own) in &profiles {
        let builtin = BUILTIN_PROFILES.contains(&name);
        let (inherited, chain) = inherited(&profiles, name);
        if builtin && let Some((file, parent)) = inherits(own) {
            let why = match name {
                "fuzz" => format!(
                    "`fuzz` is a built-in profile of subrosa, and each target unit in it takes the flags of libFuzzer. \
                     It takes the settings of `{parent}`"
                ),
                _ => format!("a built-in native profile inherits nothing, so it takes the settings of `{parent}`"),
            };
            report.push(line("SR3004", file, format!("`profile.{name}.inherits`"), &why));
        }
        // A built-in native profile inherits nothing, so it holds each setting that it inherits. The `RUSTFLAGS` of
        // `cargo fuzz build` keep Cargo from reading its own, so `fuzz` takes no key of them.
        let (settings, flags) = match builtin {
            true if name == "fuzz" => (inherited.clone(), &[][..]),
            true => (inherited.clone(), flags),
            false => (own.iter().collect(), &[][..]),
        };
        let mut body = text.part();
        // The settings of `build-override`, of `package."*"`, and of each other package.
        let (mut host, mut every) = (text.part(), text.part());
        // Each other package, with the specs of Cargo that name it.
        let mut packages: Vec<(&str, Vec<&str>, Text)> = Vec::new();
        for &&(file, setting, value) in &settings {
            // A setting of a table of the profile has the path of its key (`project::cargo`), whose last segment names it.
            let (table, leaf) = setting
                .rsplit_once('.')
                .map_or((None, setting), |(table, leaf)| (Some(table), leaf));
            let flagged = flags
                .iter()
                .any(|(key, _, class)| *key == leaf && (table.is_none() || *class));
            if flagged {
                continue;
            }
            let what = format!("`profile.{name}.{setting}`");
            // Cargo reads `inherits` only at the top of a profile.
            if table.is_some() && leaf == "inherits" {
                if own.iter().any(|(_, key, _)| *key == setting) {
                    let why = "Cargo ignores `inherits` in a table of a package or of `build-override`";
                    report.push(line("SR3002", file, what, why));
                }
                continue;
            }
            let Some(value) = native(leaf, value) else {
                match table::manifest(&["profile", name, leaf]) {
                    // The line of the profile that sets the setting names it.
                    _ if !own.iter().any(|(_, key, _)| *key == setting) => {}
                    Some(row) => report.push(row_line(row, file, what)),
                    None => report.push(line("SR3002", file, what, "Cargo has no such key")),
                }
                continue;
            };
            let lines = match table.map(|table| table.strip_prefix("package.").ok_or(table)) {
                None => &mut body,
                Some(Err(_)) => &mut host,
                Some(Ok("*")) => &mut every,
                Some(Ok(spec)) => {
                    // A spec with a version names a package of each version.
                    let package = spec.split_once('@').map_or(spec, |(package, _)| package);
                    if package != spec && own.iter().any(|(_, key, _)| *key == setting) {
                        let why = format!("the settings take each version of `{package}`");
                        report.push(line("SR3004", file, what, &why));
                    }
                    let at = packages
                        .iter()
                        .position(|(held, ..)| *held == package)
                        .unwrap_or_else(|| {
                            packages.push((package, Vec::new(), text.part()));
                            packages.len() - 1
                        });
                    if !packages[at].1.contains(&spec) {
                        packages[at].1.push(spec);
                    }
                    &mut packages[at].2
                }
            };
            let native = if leaf == "codegen-backend" { "rustflags" } else { leaf };
            if !lines.lines().any(|held| held.split(" = ").next() == Some(native)) {
                // The key of Cargo: in `profile.<name>`, in its table `build-override` or `package.<spec>`, if any.
                let mut cargo = vec!["profile", name];
                match table.map(|table| table.strip_prefix("package.").ok_or(table)) {
                    Some(Ok(spec)) => cargo.extend(["package", spec]),
                    Some(Err(table)) => cargo.push(table),
                    None => {}
                }
                cargo.push(leaf);
                lines.item(&cargo);
                writeln!(lines, "{native} = {value}").unwrap_or_default();
            }
        }
        let mut classes = text.part();
        for (setting, value, class) in flags {
            writeln!(body, "{setting} = {value}").unwrap_or_default();
            if *class {
                writeln!(classes, "{setting} = {value}").unwrap_or_default();
            }
        }
        let debug = if line_tables { "\"line-tables\"" } else { "\"full\"" };
        // Cargo has no `dist` and no `profiling` of its own. So the profile holds each value of Cargo that the native
        // defaults of the name change.
        let dev = chain.last() == Some(&"dev");
        let units = if dev { "256" } else { "16" };
        let changed: &[(&str, &str)] = match name {
            "dist" if !own.is_empty() => &[("lto", "false"), ("codegen-units", units), ("strip", "false")],
            "profiling" if !own.is_empty() => &[("debug", "\"none\""), ("frame-pointers", "false")],
            _ => &[],
        };
        let checks = [
            ("opt-level", "0"),
            ("debug", debug),
            ("overflow-checks", "true"),
            ("debug-assertions", "true"),
        ];
        for (setting, value) in (checks.iter().filter(|_| dev && !changed.is_empty())).chain(changed) {
            if !body.lines().any(|held| held.split(" = ").next() == Some(*setting)) {
                writeln!(body, "{setting} = {value}").unwrap_or_default();
            }
        }
        // Native development profiles give dependencies their own optimization and debug settings.
        let base = chain.iter().find(|name| BUILTIN_PROFILES.contains(name));
        let mut deps = text.part();
        if matches!(base, Some(&"dev" | &"test")) {
            if builtin && line_tables && !body.lines().any(|line| line.starts_with("debug = ")) {
                writeln!(body, "debug = {debug}").unwrap_or_default();
            }
            for (setting, cargo) in [("opt-level", "0"), ("debug", debug)] {
                if every.lines().any(|held| held.split(" = ").next() == Some(setting)) {
                    continue;
                }
                let value = match inherited.iter().find(|(_, key, _)| *key == setting) {
                    Some((_, _, value)) => native(setting, value),
                    None => Some(cargo.to_owned()),
                };
                if let Some(value) = value.filter(|_| !flagged(setting)) {
                    writeln!(deps, "{setting} = {value}").unwrap_or_default();
                }
            }
        }
        deps.append(&classes);
        host.append(&classes);
        if !body.is_empty() {
            text.table(&format!("[profile.{}]", key(name)), &[&["profile", name]], &body);
        }
        let overridden = ["profile", name, "build-override"];
        for (table, from, lines) in [("deps", &[][..], &deps), ("host", &[&overridden[..]][..], &host)] {
            if !lines.is_empty() {
                text.table(&format!("[profile.{}.{table}]", key(name)), from, lines);
            }
        }
        if !every.is_empty() {
            let header = format!("[profile.{}.packages.{}]", key(name), key(THIRD_PARTY));
            text.table(&header, &[&["profile", name, "package", "*"]], &every);
        }
        for (package, specs, lines) in &packages {
            let from: Vec<[&str; 4]> = specs.iter().map(|spec| ["profile", name, "package", spec]).collect();
            let from: Vec<&[&str]> = from.iter().map(|path| &path[..]).collect();
            text.table(
                &format!("[profile.{}.packages.{}]", key(name), key(package)),
                &from,
                lines,
            );
        }
    }
}

/// Each profile of `sources` with its settings, each with the file that sets it. Each source is a file with its profiles,
/// from the lowest precedence. A setting of a later file takes the place of the same setting of an earlier one.
fn merged<'s>(sources: &Sources<'s>) -> Vec<(&'s str, Vec<ProfileSetting<'s>>)> {
    let mut profiles: Vec<(&str, Vec<ProfileSetting<'_>>)> = Vec::new();
    for &(file, list) in sources {
        for (name, own) in list {
            let at = profiles.iter().position(|(held, _)| held == name).unwrap_or_else(|| {
                profiles.push((name, Vec::new()));
                profiles.len() - 1
            });
            for (key, value) in own {
                let settings = &mut profiles[at].1;
                match settings.iter_mut().find(|(_, held, _)| held == key) {
                    Some(setting) => *setting = (file, key, value),
                    None => settings.push((file, key, value)),
                }
            }
        }
    }
    profiles
}

/// Whether `cargo fuzz build` keeps the setting `setting` of `[profile.release]`, whose settings are `release`
/// (cargo-fuzz 0.13.2, `FuzzProject::cargo`). It sets `profile.release.debug` to `line-tables-only`, and its `RUSTFLAGS`
/// give each target unit `-Cdebug-assertions` and `-Ccodegen-units=1`. So `overflow-checks` follows `debug-assertions`,
/// unless the profile of the unit turns `debug-assertions` on. `RUSTFLAGS` reach no host unit, so `build-override` keeps
/// each setting.
fn fuzzed(setting: &str, release: &[ProfileSetting<'_>]) -> bool {
    let (table, leaf) = setting.rsplit_once('.').unwrap_or(("", setting));
    let asserts = |key: &str| {
        (release.iter())
            .find(|&&(_, held, _)| held == key)
            .map(|(.., value)| matches!(value, Setting::Flag(true)))
    };
    match leaf {
        _ if table == "build-override" => true,
        "debug" => !table.is_empty(),
        "debug-assertions" | "codegen-units" => false,
        "overflow-checks" => (asserts(&format!("{table}.debug-assertions")))
            .or_else(|| asserts("debug-assertions"))
            .unwrap_or(false),
        _ => true,
    }
}

/// The settings of the profile `name` under the settings of each profile that it inherits, from the farthest one. Also
/// each profile on the way, from `name`. Cargo's `test` inherits `dev`, and its `bench` inherits `release`.
fn inherited<'p, 's: 'p>(
    profiles: &'p [(&'p str, Vec<ProfileSetting<'s>>)],
    name: &'p str,
) -> (Vec<&'p ProfileSetting<'s>>, Vec<&'p str>) {
    let (mut settings, mut chain): (Vec<&ProfileSetting<'s>>, _) = (Vec::new(), Vec::new());
    let mut next = Some(name);
    for _ in 0..=profiles.len() {
        let Some(name) = next else {
            break;
        };
        chain.push(name);
        let table = profiles.iter().find(|(held, _)| *held == name).map(|(_, table)| table);
        let mut taken: Vec<&ProfileSetting<'_>> = (table.into_iter().flatten())
            .filter(|(_, key, _)| *key != "inherits" && !settings.iter().any(|(_, setting, _)| setting == key))
            .collect();
        taken.append(&mut settings);
        settings = taken;
        next = (table.and_then(|table| inherits(table)).map(|(_, parent)| parent)).or(match name {
            "test" => Some("dev"),
            "bench" => Some("release"),
            _ => None,
        });
    }
    (settings, chain)
}

/// The native value of the Cargo profile setting `setting = value`. `None` when native profiles have no such value.
fn native(setting: &str, value: &Setting) -> Option<String> {
    match (setting, value) {
        ("opt-level", Setting::Number(level)) => Some(level.to_string()),
        ("opt-level", Setting::Text(level)) => Some(quote(level)),
        ("debug", Setting::Flag(false) | Setting::Number(0)) => Some(quote("none")),
        ("debug", Setting::Number(1)) => Some(quote("limited")),
        ("debug", Setting::Flag(true) | Setting::Number(2)) => Some(quote("full")),
        ("debug", Setting::Text(level)) => debug_level(level).map(quote),
        ("split-debuginfo", Setting::Text(layout)) if crate::project::SPLIT_DEBUGINFO.contains(&layout.as_str()) => {
            Some(quote(layout))
        }
        ("lto", Setting::Flag(true)) => Some(quote("fat")),
        ("lto", Setting::Flag(false)) => Some("false".to_owned()),
        ("lto", Setting::Text(lto)) if matches!(lto.as_str(), "off" | "thin" | "fat") => Some(quote(lto)),
        ("codegen-units", Setting::Number(units)) => Some(units.to_string()),
        ("panic", Setting::Text(panic)) if crate::project::PANIC.contains(&panic.as_str()) => Some(quote(panic)),
        ("strip", Setting::Flag(strip)) => Some(strip.to_string()),
        ("strip", Setting::Text(strip)) if strip == "none" => Some("false".to_owned()),
        ("strip", Setting::Text(strip)) if strip == "symbols" => Some("true".to_owned()),
        ("overflow-checks" | "debug-assertions", Setting::Flag(flag)) => Some(flag.to_string()),
        ("inherits", Setting::Text(parent)) => Some(quote(parent)),
        ("codegen-backend", Setting::Text(name)) => Some(string_array([format!("-Zcodegen-backend={name}")])),
        _ => None,
    }
}

/// The native `debug` level of the name `level` of a debug level of Cargo and rustc. `None` for another name.
fn debug_level(level: &str) -> Option<&'static str> {
    match level {
        "none" => Some("none"),
        "line-directives-only" => Some("line-directives"),
        "line-tables-only" => Some("line-tables"),
        "limited" => Some("limited"),
        "full" => Some("full"),
        _ => None,
    }
}

/// The profile that the settings of a profile inherit, with the file that sets it.
fn inherits<'s>(settings: &[ProfileSetting<'s>]) -> Option<(&'s str, &'s str)> {
    settings.iter().find_map(|&(file, key, value)| match value {
        Setting::Text(parent) if key == "inherits" => Some((file, parent.as_str())),
        _ => None,
    })
}
